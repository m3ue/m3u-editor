//! The User operations.

use serde_json::json;

use super::Doc;

pub(super) fn operations() -> Vec<Doc> {
    vec![
        Doc::new("get", "/user/playlists", "user.playlists", "User")
            .summary("Get your Playlists")
            .description("Returns an array of your Playlists, Custom Playlists, Merged Playlists, and Playlist\nAliases with detailed information including channel counts and proxy settings. This is\nuseful for calling the Playlist/Custom Playlist/Merged Playlist/Playlist Alias endpoints\nas a UUID is required. Use `type` (`playlist`, `custom_playlist`, `merged_playlist`, or\n`playlist_alias`) to tell them apart. `last_sync`/`status`/`source_type` are only\nmeaningful for standard playlists and are always `null` on the other types, since they\ndon't sync from a source of their own.")
            .responses(json!({
                "200": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "array",
                                "items": {
                                    "$ref": "#/components/schemas/PlaylistSummary"
                                }
                            }
                        }
                    }
                },
                "401": {
                    "description": "An error\n\nUnauthenticated",
                    "content": {
                        "application/json": {
                            "schema": {
                                "anyOf": [
                                    {
                                        "type": "object",
                                        "properties": {
                                            "message": {
                                                "type": "string",
                                                "description": "Error overview.",
                                                "examples": [
                                                    "Unauthorized"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "message"
                                        ]
                                    },
                                    {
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
                                ]
                            }
                        }
                    }
                }
            })),
        Doc::new("get", "/user/epgs", "user.epgs", "User")
            .summary("Get your EPGs")
            .description("Returns an array of your EPGs with detailed information including channel counts\nand sync status. This is useful for calling the EPG endpoints as a UUID is required.")
            .responses(json!({
                "200": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "array",
                                "items": {
                                    "$ref": "#/components/schemas/EpgSummary"
                                }
                            }
                        }
                    }
                },
                "401": {
                    "description": "An error\n\nUnauthenticated",
                    "content": {
                        "application/json": {
                            "schema": {
                                "anyOf": [
                                    {
                                        "type": "object",
                                        "properties": {
                                            "message": {
                                                "type": "string",
                                                "description": "Error overview.",
                                                "examples": [
                                                    "Unauthorized"
                                                ]
                                            }
                                        },
                                        "required": [
                                            "message"
                                        ]
                                    },
                                    {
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
                                ]
                            }
                        }
                    }
                }
            })),
    ]
}
