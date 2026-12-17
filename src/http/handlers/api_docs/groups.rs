//! The Groups operations.

use serde_json::json;

use super::Doc;

pub(super) fn operations() -> Vec<Doc> {
    vec![
        Doc::new("patch", "/group/{id}", "groups.update", "Groups")
            .summary("Update a group")
            .description("Update specific fields of a group. Only the provided fields will be updated. A `name`\nupdate is stored as the group's effective display name (`name`), the same column the\nFilament Name field writes to, so the rename is reflected consistently everywhere -\nlist/detail responses, the channel's group field and generated playlist output.")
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
                                "name": {
                                    "type": [
                                        "string",
                                        "null"
                                    ],
                                    "maxLength": 255
                                },
                                "sort_order": {
                                    "type": "number",
                                    "minimum": 0
                                },
                                "enabled": {
                                    "type": "boolean"
                                },
                                "type": {
                                    "type": "string",
                                    "enum": [
                                        "live",
                                        "vod"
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
                                        "const": "Group updated successfully"
                                    },
                                    "data": {
                                        "$ref": "#/components/schemas/Group"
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
                                                "const": "Cannot change a merged group's type while it has child groups"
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
                                                "const": "Cannot change group type while it contains channels of the opposite type"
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
                                        "const": "Group not found"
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
        Doc::new("delete", "/group/{id}", "groups.destroy", "Groups")
            .summary("Delete a group")
            .description("For safety, only custom groups can be deleted through the API.\nIf channels exist, provide `target_group_id` to move channels first, or `force=true`\nto allow deleting the group. Any group channels will be orphaned (without a group).")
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
                    "name": "target_group_id",
                    "in": "query",
                    "schema": {
                        "type": [
                            "integer",
                            "null"
                        ]
                    }
                },
                {
                    "name": "force",
                    "in": "query",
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
                                    "success": {
                                        "type": "boolean"
                                    },
                                    "message": {
                                        "type": "string",
                                        "const": "Group deleted successfully"
                                    },
                                    "data": {
                                        "type": "object",
                                        "properties": {
                                            "id": {
                                                "type": "integer"
                                            },
                                            "name": {
                                                "type": "string"
                                            },
                                            "moved_channels": {
                                                "type": "integer",
                                                "const": 0
                                            },
                                            "orphaned_channels": {
                                                "type": "string"
                                            }
                                        },
                                        "required": [
                                            "id",
                                            "name",
                                            "moved_channels",
                                            "orphaned_channels"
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
                                    "message": {
                                        "type": "string",
                                        "const": "Group contains channels. Provide target_group_id to move channels first, or force=true to delete channels with the group"
                                    },
                                    "data": {
                                        "type": "object",
                                        "properties": {
                                            "channels_in_group": {
                                                "type": "integer",
                                                "minimum": 0
                                            }
                                        },
                                        "required": [
                                            "channels_in_group"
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
                                                "const": "Target group must be the same type as the source group"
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
                                                "const": "Target group must belong to the same playlist"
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
                                                "const": "Target group not found"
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
                                                "const": "Target group must be different from the group being deleted"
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
                                        "const": "Only custom groups can be deleted through the API"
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
                                        "const": "Group not found"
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
        Doc::new("get", "/group/{id}", "groups.show", "Groups")
            .summary("Get a single group")
            .description("Retrieve detailed information about a specific group by ID.")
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
                                        "$ref": "#/components/schemas/Group"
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
                                        "const": "You do not have permission to access this group"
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
                                        "const": "Group not found"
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
        Doc::new("post", "/group/{id}/move-channels", "groups.move-channels", "Groups")
            .summary("Move all channels from one group to another group")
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
                                "target_group_id": {
                                    "type": "integer"
                                }
                            },
                            "required": [
                                "target_group_id"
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
                                        "const": "Channels moved successfully"
                                    },
                                    "data": {
                                        "type": "object",
                                        "properties": {
                                            "source_group_id": {
                                                "type": "integer"
                                            },
                                            "target_group_id": {
                                                "type": "integer"
                                            },
                                            "moved_channels": {
                                                "type": "integer",
                                                "minimum": 0
                                            }
                                        },
                                        "required": [
                                            "source_group_id",
                                            "target_group_id",
                                            "moved_channels"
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
                                                "const": "Target group cannot be a merged group"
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
                                                "const": "Target group must be the same type as the source group"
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
                                                "const": "Target group must belong to the same playlist"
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
                                                "const": "Target group not found"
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
                                                "const": "Target group must be different from the source group"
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
                                        "const": "Group not found"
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
        Doc::new("get", "/group/get", "groups.index", "Groups")
            .summary("List groups")
            .description("Retrieve a list of channel groups for the authenticated user.\nSupports filtering by playlist and includes channel counts.")
            .parameters(json!([
                {
                    "name": "playlist_uuid",
                    "in": "query",
                    "description": "Filter groups by playlist UUID.",
                    "schema": {
                        "type": "string"
                    },
                    "example": "abc-123-def"
                },
                {
                    "name": "with_channels",
                    "in": "query",
                    "description": "Include channel count statistics. Defaults to true.",
                    "schema": {
                        "type": "boolean"
                    },
                    "example": true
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
                                            "$ref": "#/components/schemas/GroupSummary"
                                        }
                                    },
                                    "meta": {
                                        "type": "object",
                                        "properties": {
                                            "total": {
                                                "type": "integer",
                                                "minimum": 0
                                            }
                                        },
                                        "required": [
                                            "total"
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
    ]
}
