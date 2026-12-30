//! The Dispatcharr operations.

use serde_json::json;

use super::Doc;

pub(super) fn operations() -> Vec<Doc> {
    vec![
        Doc::new("get", "/proxy/ts/stream/{uuid}", "dispatcharr.proxy.stream", "Dispatcharr")
            .summary("Stream a channel")
            .description("Dispatcharr-compatible stream endpoint used by the emby-xtream plugin. Takes the\n`uuid` a login got from `/api/channels/channels/` or `/api/vod/movies/{streamId}/`, which\nplays only while that login works and its playlist has the channel. Streams through\nm3u-proxy when the playlist has the proxy enabled, or redirects to the stream URL.")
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
                                        "const": "Channel not found"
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
