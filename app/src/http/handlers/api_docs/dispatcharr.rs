//! The Dispatcharr operations.

use serde_json::json;

use super::Doc;

pub(super) fn operations() -> Vec<Doc> {
    vec![
        Doc::new("get", "/proxy/ts/stream/{uuid}", "dispatcharr.proxy.stream", "Dispatcharr")
            .summary("Stream a channel")
            .description("Dispatcharr-compatible stream endpoint used by the emby-xtream plugin. Looks up the\nchannel by its stable UUID and resolves the playlist from the optional Dispatcharr\nbearer token (falling back to the channel's own playlist), then streams through\nm3u-proxy when the playlist has the proxy enabled, or redirects to the stream URL.")
            .public()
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
                "404": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "error": {
                                        "type": "string",
                                        "enum": [
                                            "Channel not found",
                                            "Playlist not found"
                                        ]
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
                    "description": "The stream, when the playlist has the proxy enabled.",
                    "content": {
                        "video/mp2t": {
                            "schema": {
                                "type": "string",
                                "format": "binary"
                            }
                        }
                    }
                },
                "302": {
                    "description": "Redirect to the channel stream URL, when the playlist does not use the proxy.",
                    "content": {
                        "text/html": {
                            "schema": {
                                "type": "string"
                            }
                        }
                    }
                }
            })),
    ]
}
