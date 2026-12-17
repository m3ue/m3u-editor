//! The DVR operations.

use serde_json::json;

use super::Doc;

pub(super) fn operations() -> Vec<Doc> {
    vec![
        Doc::new("get", "/recordings", "dispatcharr.dvr.recordings.index", "DVR")
            .summary("List recordings")
            .description("Every recording visible to the caller, in Dispatcharr's shape: a thin row\nwith the descriptive fields nested in `custom_properties`.")
            .responses(json!({
                "200": {
                    "description": "Array of `Recording`",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "array",
                                "items": {
                                    "$ref": "#/components/schemas/Recording"
                                }
                            }
                        }
                    }
                },
                "401": {
                    "description": "Missing, invalid or expired API token.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "Invalid token."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "The API token lacks the ability this endpoint requires, or its owner has no DVR access.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "You do not have permission to perform this action."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                }
            })),
        Doc::new("post", "/recordings", "dispatcharr.dvr.recordings.store", "DVR")
            .summary("Schedule a recording")
            .description("Body: {channel, start_time, end_time, custom_properties: {program: {...}}}.\nStored as a Manual rule, which the scheduler turns into a Scheduled\nrecording synchronously; that recording is returned.")
            .body(json!({
                "required": true,
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "properties": {
                                "channel": {
                                    "type": "integer"
                                },
                                "start_time": {
                                    "type": "string",
                                    "format": "date-time"
                                },
                                "end_time": {
                                    "type": "string",
                                    "format": "date-time"
                                },
                                "custom_properties": {
                                    "type": [
                                        "object",
                                        "null"
                                    ],
                                    "properties": {
                                        "program": {
                                            "type": "string"
                                        }
                                    }
                                }
                            },
                            "required": [
                                "channel",
                                "start_time",
                                "end_time"
                            ]
                        }
                    }
                }
            }))
            .responses(json!({
                "201": {
                    "description": "`Recording`",
                    "content": {
                        "application/json": {
                            "schema": {
                                "$ref": "#/components/schemas/Recording"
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
                                            "non_field_errors": {
                                                "type": "array",
                                                "prefixItems": [
                                                    {
                                                        "type": "string",
                                                        "const": "The recording could not be scheduled. It may already be scheduled, or the DVR is at capacity."
                                                    }
                                                ],
                                                "minItems": 1,
                                                "maxItems": 1
                                            }
                                        },
                                        "required": [
                                            "non_field_errors"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "non_field_errors": {
                                                "type": "array",
                                                "prefixItems": [
                                                    {
                                                        "type": "string",
                                                        "const": "DVR is not enabled for this channel."
                                                    }
                                                ],
                                                "minItems": 1,
                                                "maxItems": 1
                                            }
                                        },
                                        "required": [
                                            "non_field_errors"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "non_field_errors": {
                                                "type": "array",
                                                "prefixItems": [
                                                    {
                                                        "type": "string",
                                                        "const": "End time must be in the future."
                                                    }
                                                ],
                                                "minItems": 1,
                                                "maxItems": 1
                                            }
                                        },
                                        "required": [
                                            "non_field_errors"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "channel": {
                                                "type": "array",
                                                "prefixItems": [
                                                    {
                                                        "type": "string"
                                                    }
                                                ],
                                                "minItems": 1,
                                                "maxItems": 1
                                            }
                                        },
                                        "required": [
                                            "channel"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "additionalProperties": {
                                            "type": "array",
                                            "items": {
                                                "type": "string"
                                            }
                                        }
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
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "const": "A recording for this time window already exists."
                                    },
                                    "id": {}
                                },
                                "required": [
                                    "detail",
                                    "id"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "description": "Missing, invalid or expired API token.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "Invalid token."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "The API token lacks the ability this endpoint requires, or its owner has no DVR access.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "You do not have permission to perform this action."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                }
            })),
        Doc::new("post", "/recordings/bulk-delete-upcoming", "dispatcharr.dvr.recordings.bulk-delete-upcoming", "DVR")
            .summary("Cancel all upcoming recordings")
            .description("Cancels every still-scheduled recording that has not started yet.")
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
                                    "removed": {
                                        "type": "integer",
                                        "const": 0
                                    }
                                },
                                "required": [
                                    "success",
                                    "removed"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "description": "Missing, invalid or expired API token.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "Invalid token."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "The API token lacks the ability this endpoint requires, or its owner has no DVR access.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "You do not have permission to perform this action."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                }
            })),
        Doc::new("get", "/recordings/{id}", "dispatcharr.dvr.recordings.show", "DVR")
            .summary("Get a recording")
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
                    "description": "`Recording`",
                    "content": {
                        "application/json": {
                            "schema": {
                                "$ref": "#/components/schemas/Recording"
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
                                    "detail": {
                                        "type": "string",
                                        "const": "Not found."
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "description": "Missing, invalid or expired API token.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "Invalid token."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "The API token lacks the ability this endpoint requires, or its owner has no DVR access.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "You do not have permission to perform this action."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                }
            })),
        Doc::new("delete", "/recordings/{id}", "dispatcharr.dvr.recordings.destroy", "DVR")
            .summary("Delete a recording")
            .description("Stops the recording if it is scheduled or in progress, then deletes it and its files.")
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
                "204": {
                    "description": "No content"
                },
                "404": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "const": "Not found."
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "description": "Missing, invalid or expired API token.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "Invalid token."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "The API token lacks the ability this endpoint requires, or its owner has no DVR access.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "You do not have permission to perform this action."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                }
            })),
        Doc::new("post", "/recordings/{id}/stop", "dispatcharr.dvr.recordings.stop", "DVR")
            .summary("Stop a recording")
            .description("Stops a recording early, keeping whatever was already captured.")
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
                                    "status": {
                                        "type": "string",
                                        "const": "stopped"
                                    }
                                },
                                "required": [
                                    "success",
                                    "status"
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
                                "type": "object",
                                "properties": {
                                    "success": {
                                        "type": "boolean"
                                    },
                                    "error": {
                                        "type": "string",
                                        "enum": [
                                            "Recording is already scheduled",
                                            "Recording is already recording",
                                            "Recording is already stopped",
                                            "Recording is already completed",
                                            "Recording is already interrupted"
                                        ]
                                    }
                                },
                                "required": [
                                    "success",
                                    "error"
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
                                    "detail": {
                                        "type": "string",
                                        "const": "Not found."
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "description": "Missing, invalid or expired API token.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "Invalid token."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "The API token lacks the ability this endpoint requires, or its owner has no DVR access.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "You do not have permission to perform this action."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                }
            })),
        Doc::new("post", "/recordings/{id}/extend", "dispatcharr.dvr.recordings.extend", "DVR")
            .summary("Extend a scheduled recording")
            .description("Body: {extra_minutes}. Only recordings that have not started yet can be\nextended: the proxy is handed a fixed duration when the recording starts,\nso a running recording's end time cannot be moved.")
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
                                "extra_minutes": {
                                    "type": "string"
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
                                    "new_end_time": {
                                        "type": "string"
                                    }
                                },
                                "required": [
                                    "success",
                                    "new_end_time"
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
                                            "success": {
                                                "type": "boolean"
                                            },
                                            "error": {
                                                "type": "string",
                                                "const": "Recording has already finished"
                                            }
                                        },
                                        "required": [
                                            "success",
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "success": {
                                                "type": "boolean"
                                            },
                                            "error": {
                                                "type": "string",
                                                "const": "extra_minutes must be a positive integer"
                                            }
                                        },
                                        "required": [
                                            "success",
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
                                "type": "object",
                                "properties": {
                                    "success": {
                                        "type": "boolean"
                                    },
                                    "error": {
                                        "type": "string",
                                        "const": "A recording that is already in progress cannot be extended"
                                    }
                                },
                                "required": [
                                    "success",
                                    "error"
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
                                    "detail": {
                                        "type": "string",
                                        "const": "Not found."
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "description": "Missing, invalid or expired API token.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "Invalid token."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "The API token lacks the ability this endpoint requires, or its owner has no DVR access.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "You do not have permission to perform this action."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                }
            })),
        Doc::new("post", "/recordings/{id}/update-metadata", "dispatcharr.dvr.recordings.update-metadata", "DVR")
            .summary("Update recording metadata")
            .description("Body: {title?, description?}. Blank values are ignored. A completed recording\nis re-integrated into the VOD library so the new title shows up there too.")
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
                                "title": {
                                    "type": "string",
                                    "description": "New title. Blank values are ignored."
                                },
                                "description": {
                                    "type": "string",
                                    "description": "New description. Blank values are ignored."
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
                                    }
                                },
                                "required": [
                                    "success"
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
                                            "success": {
                                                "type": "boolean"
                                            },
                                            "error": {
                                                "type": "string",
                                                "const": "Title and description cannot be blank"
                                            }
                                        },
                                        "required": [
                                            "success",
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "success": {
                                                "type": "boolean"
                                            },
                                            "error": {
                                                "type": "string",
                                                "const": "No fields to update"
                                            }
                                        },
                                        "required": [
                                            "success",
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
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "const": "Not found."
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "description": "Missing, invalid or expired API token.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "Invalid token."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "The API token lacks the ability this endpoint requires, or its owner has no DVR access.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "You do not have permission to perform this action."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                }
            })),
        Doc::new("post", "/recordings/{id}/refresh-artwork", "dispatcharr.dvr.recordings.refresh-artwork", "DVR")
            .summary("Refresh recording artwork")
            .description("Re-runs TMDB/TVMaze metadata enrichment (and the VOD integration that follows\nit) for a completed recording.")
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
                                        "type": "string",
                                        "const": "Artwork refresh started"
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
                "400": {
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
                                            "error": {
                                                "type": "string",
                                                "const": "Metadata enrichment is disabled for this DVR"
                                            }
                                        },
                                        "required": [
                                            "success",
                                            "error"
                                        ]
                                    },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "success": {
                                                "type": "boolean"
                                            },
                                            "error": {
                                                "type": "string",
                                                "const": "Artwork can only be refreshed for a completed recording"
                                            }
                                        },
                                        "required": [
                                            "success",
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
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "const": "Not found."
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "description": "Missing, invalid or expired API token.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "Invalid token."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "The API token lacks the ability this endpoint requires, or its owner has no DVR access.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "You do not have permission to perform this action."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                }
            })),
        Doc::new("post", "/recordings/{id}/comskip", "dispatcharr.dvr.recordings.comskip", "DVR")
            .summary("Run commercial detection")
            .description("Queues commercial detection on the recording file, overwriting any existing EDL.")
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
                                    "queued": {
                                        "type": "boolean"
                                    }
                                },
                                "required": [
                                    "success",
                                    "queued"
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
                                "type": "object",
                                "properties": {
                                    "success": {
                                        "type": "boolean"
                                    },
                                    "error": {
                                        "type": "string",
                                        "const": "Recording file is not available"
                                    }
                                },
                                "required": [
                                    "success",
                                    "error"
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
                                    "detail": {
                                        "type": "string",
                                        "const": "Not found."
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "description": "Missing, invalid or expired API token.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "Invalid token."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "The API token lacks the ability this endpoint requires, or its owner has no DVR access.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "You do not have permission to perform this action."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                }
            })),
        Doc::new("get", "/recordings/{id}/file", "dispatcharr.dvr.recordings.file", "DVR")
            .summary("Stream a recording")
            .description("Streams the finished file (with range support), or the live HLS playlist\nwhile the recording is still in progress. Completed recordings are usually\nMPEG-TS, but can be MP4 or Matroska depending on the DVR's output settings.")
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
                "404": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "const": "Not found."
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "200": {
                    "description": "The recording file.",
                    "content": {
                        "video/mp2t": {
                            "schema": {
                                "type": "string",
                                "format": "binary"
                            }
                        }
                    }
                },
                "401": {
                    "description": "Missing, invalid or expired API token.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "Invalid token."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "The API token lacks the ability this endpoint requires, or its owner has no DVR access.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "You do not have permission to perform this action."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                }
            })),
        Doc::new("get", "/recordings/{id}/hls/{path}", "dispatcharr.dvr.recordings.hls", "DVR")
            .summary("Live HLS playlist")
            .description("Live HLS playlist for an in-progress recording. Segment URLs point straight at\nthe proxy, so only the playlist itself is served here. Once the recording has\nfinished, redirects to the file endpoint like Dispatcharr does.")
            .parameters(json!([
                {
                    "name": "id",
                    "in": "path",
                    "required": true,
                    "schema": {
                        "type": "integer"
                    }
                },
                {
                    "name": "path",
                    "in": "path",
                    "required": true,
                    "schema": {
                        "type": "string"
                    }
                },
                {
                    "name": "token",
                    "in": "query",
                    "schema": {
                        "type": "string"
                    }
                }
            ]))
            .responses(json!({
                "404": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "const": "Not found."
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "200": {
                    "description": "The live HLS playlist.",
                    "content": {
                        "application/vnd.apple.mpegurl": {
                            "schema": {
                                "type": "string"
                            }
                        }
                    }
                },
                "401": {
                    "description": "Missing, invalid or expired API token.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "Invalid token."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "The API token lacks the ability this endpoint requires, or its owner has no DVR access.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "You do not have permission to perform this action."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                }
            })),
        Doc::new("get", "/series-rules", "dispatcharr.dvr.series-rules.index", "DVR")
            .summary("List series rules")
            .responses(json!({
                "200": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "rules": {
                                        "type": "array",
                                        "items": {
                                            "$ref": "#/components/schemas/SeriesRule"
                                        }
                                    }
                                },
                                "required": [
                                    "rules"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "description": "Missing, invalid or expired API token.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "Invalid token."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "The API token lacks the ability this endpoint requires, or its owner has no DVR access.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "You do not have permission to perform this action."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                }
            })),
        Doc::new("post", "/series-rules", "dispatcharr.dvr.series-rules.store", "DVR")
            .summary("Create or update a series rule")
            .description("Creates the rule, or updates the existing rule for the same show (Dispatcharr\nupserts by tvg_id + title; m3u-editor keeps one series rule per show).")
            .body(json!({
                "required": true,
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "properties": {
                                "title": {
                                    "type": "string",
                                    "description": "Series title to match.",
                                    "examples": [
                                        "Evening News"
                                    ]
                                },
                                "tvg_id": {
                                    "type": "string",
                                    "description": "EPG channel id. Pins the rule to the lowest-numbered channel mapped to it; omit to match on any channel.",
                                    "examples": [
                                        "news.us"
                                    ]
                                },
                                "channel_id": {
                                    "type": "integer",
                                    "description": "Channel to pin the rule to. Takes precedence over tvg_id."
                                },
                                "mode": {
                                    "type": "string",
                                    "description": "all records every airing, new only airings flagged as new.",
                                    "default": "all",
                                    "examples": [
                                        "all"
                                    ]
                                },
                                "title_mode": {
                                    "type": "string",
                                    "description": "exact, contains, or search (treated as contains). regex is rejected.",
                                    "default": "exact"
                                }
                            },
                            "required": [
                                "title"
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
                                    "rules": {
                                        "type": "array",
                                        "items": {
                                            "$ref": "#/components/schemas/SeriesRule"
                                        }
                                    }
                                },
                                "required": [
                                    "success",
                                    "rules"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "description": "Missing, invalid or expired API token.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "Invalid token."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "The API token lacks the ability this endpoint requires, or its owner has no DVR access.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "You do not have permission to perform this action."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                }
            })),
        Doc::new("delete", "/series-rules", "dispatcharr.dvr.series-rules.destroy", "DVR")
            .summary("Delete a series rule")
            .description("Deletes the matching rule(s) and cancels their upcoming scheduled recordings.\nRecordings that already captured footage are kept.")
            .parameters(json!([
                {
                    "name": "title",
                    "in": "query",
                    "description": "Series title of the rule to delete. Takes precedence over tvg_id. Either title or tvg_id is required.",
                    "schema": {
                        "type": "string"
                    }
                },
                {
                    "name": "tvg_id",
                    "in": "query",
                    "description": "Delete the rules pinned to channels mapped to this EPG channel id. Either title or tvg_id is required.",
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
                                    "rules": {
                                        "type": "array",
                                        "items": {
                                            "$ref": "#/components/schemas/SeriesRule"
                                        }
                                    },
                                    "removed": {
                                        "type": "integer",
                                        "const": 0
                                    }
                                },
                                "required": [
                                    "success",
                                    "rules",
                                    "removed"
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
                                "type": "object",
                                "properties": {
                                    "error": {
                                        "type": "string",
                                        "const": "tvg_id or title is required"
                                    }
                                },
                                "required": [
                                    "error"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "description": "Missing, invalid or expired API token.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "Invalid token."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "The API token lacks the ability this endpoint requires, or its owner has no DVR access.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "You do not have permission to perform this action."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                }
            })),
        Doc::new("post", "/series-rules/preview", "dispatcharr.dvr.series-rules.preview", "DVR")
            .summary("Preview series rule matches")
            .description("Same body as creating a series rule plus an optional `limit` (default 25, max\n100). Returns the upcoming airings in the next 7 days the rule would match,\nwithout saving anything. `will_record` is false for airings the rule would\nskip because that episode is already recorded or scheduled.")
            .body(json!({
                "required": true,
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "properties": {
                                "title": {
                                    "type": "string",
                                    "description": "Series title to match.",
                                    "examples": [
                                        "Evening News"
                                    ]
                                },
                                "tvg_id": {
                                    "type": "string",
                                    "description": "EPG channel id. Pins the rule to the lowest-numbered channel mapped to it; omit to match on any channel.",
                                    "examples": [
                                        "news.us"
                                    ]
                                },
                                "channel_id": {
                                    "type": "integer",
                                    "description": "Channel to pin the rule to. Takes precedence over tvg_id."
                                },
                                "mode": {
                                    "type": "string",
                                    "description": "all records every airing, new only airings flagged as new.",
                                    "default": "all",
                                    "examples": [
                                        "all"
                                    ]
                                },
                                "title_mode": {
                                    "type": "string",
                                    "description": "exact, contains, or search (treated as contains). regex is rejected.",
                                    "default": "exact"
                                },
                                "limit": {
                                    "type": "integer",
                                    "description": "Maximum matches to return (1-100).",
                                    "default": 25
                                }
                            },
                            "required": [
                                "title"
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
                                    "matches": {
                                        "type": "array",
                                        "items": {
                                            "$ref": "#/components/schemas/SeriesRuleMatch"
                                        }
                                    },
                                    "total": {
                                        "type": "integer"
                                    },
                                    "limit": {
                                        "type": "integer"
                                    },
                                    "epg_found": {
                                        "type": "boolean"
                                    },
                                    "warn": {
                                        "type": "boolean"
                                    }
                                },
                                "required": [
                                    "matches",
                                    "total",
                                    "limit",
                                    "epg_found",
                                    "warn"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "description": "Missing, invalid or expired API token.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "Invalid token."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "The API token lacks the ability this endpoint requires, or its owner has no DVR access.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "You do not have permission to perform this action."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                }
            })),
        Doc::new("post", "/series-rules/evaluate", "dispatcharr.dvr.series-rules.evaluate", "DVR")
            .summary("Evaluate series rules")
            .description("Runs the scheduler for the series rules in scope (optionally only those pinned\nto channels mapped to `tvg_id`) and reports how many recordings were added.")
            .body(json!({
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "properties": {
                                "tvg_id": {
                                    "type": "string",
                                    "description": "Only evaluate rules pinned to channels mapped to this EPG channel id."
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
                                    "scheduled": {
                                        "type": "integer",
                                        "const": 0
                                    },
                                    "details": {
                                        "type": "array",
                                        "items": {
                                            "anyOf": [
                                                {
                                                    "type": "object",
                                                    "properties": {
                                                        "tvg_id": {
                                                            "anyOf": [
                                                                {
                                                                    "type": "string"
                                                                },
                                                                {
                                                                    "type": "string",
                                                                    "enum": [
                                                                        ""
                                                                    ]
                                                                }
                                                            ]
                                                        },
                                                        "title": {
                                                            "type": "string"
                                                        },
                                                        "status": {
                                                            "type": "string",
                                                            "const": "ok"
                                                        },
                                                        "created": {
                                                            "type": "number"
                                                        }
                                                    },
                                                    "required": [
                                                        "tvg_id",
                                                        "title",
                                                        "status",
                                                        "created"
                                                    ]
                                                },
                                                {
                                                    "type": "object",
                                                    "properties": {
                                                        "tvg_id": {
                                                            "type": "string"
                                                        },
                                                        "status": {
                                                            "type": "string",
                                                            "const": "no_rule"
                                                        }
                                                    },
                                                    "required": [
                                                        "tvg_id",
                                                        "status"
                                                    ]
                                                }
                                            ]
                                        }
                                    }
                                },
                                "required": [
                                    "success",
                                    "scheduled",
                                    "details"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "description": "Missing, invalid or expired API token.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "Invalid token."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "The API token lacks the ability this endpoint requires, or its owner has no DVR access.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "You do not have permission to perform this action."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                }
            })),
        Doc::new("post", "/series-rules/bulk-remove", "dispatcharr.dvr.series-rules.bulk-remove", "DVR")
            .summary("Cancel upcoming recordings for a series")
            .description("Body: {tvg_id, title?, scope: \"title\"|\"channel\"}. Cancels upcoming scheduled\nrecordings without touching the rule itself.")
            .body(json!({
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object",
                            "properties": {
                                "tvg_id": {
                                    "type": "string",
                                    "description": "EPG channel id. Either tvg_id or title is required."
                                },
                                "title": {
                                    "type": "string",
                                    "description": "Series title. Either tvg_id or title is required."
                                },
                                "scope": {
                                    "type": "string",
                                    "description": "title limits removal to the series title, channel removes every upcoming recording on the tvg_id channels (tvg_id required).",
                                    "default": "title"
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
                                    "removed": {
                                        "type": "integer",
                                        "const": 0
                                    }
                                },
                                "required": [
                                    "success",
                                    "removed"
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
                                                "const": "tvg_id is required when scope is channel"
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
                                                "const": "scope must be 'title' or 'channel'"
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
                                                "const": "tvg_id or title is required"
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
                "401": {
                    "description": "Missing, invalid or expired API token.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "Invalid token."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                },
                "403": {
                    "description": "The API token lacks the ability this endpoint requires, or its owner has no DVR access.",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "detail": {
                                        "type": "string",
                                        "description": "Why the request was rejected.",
                                        "examples": [
                                            "You do not have permission to perform this action."
                                        ]
                                    }
                                },
                                "required": [
                                    "detail"
                                ]
                            }
                        }
                    }
                }
            })),
    ]
}
