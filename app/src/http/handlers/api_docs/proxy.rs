//! The Proxy operations.

use serde_json::json;

use super::Doc;

pub(super) fn operations() -> Vec<Doc> {
    vec![
        Doc::new("get", "/proxy/status", "proxy.status", "Proxy")
            .summary("Get proxy status information")
            .description("Returns the current state of the m3u-proxy including:\n- Whether proxy is enabled\n- Proxy mode (embedded/external)\n- Proxy URL\n- Active streams count and details\n- Streams grouped by playlist\n- Proxy server info and health")
            .responses(json!({
                "200": {
                    "description": "",
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "proxy_enabled": {
                                        "type": "boolean"
                                    },
                                    "mode": {
                                        "type": "string"
                                    },
                                    "proxy_url": {
                                        "type": [
                                            "string",
                                            "null"
                                        ]
                                    },
                                    "using_failover_resolver": {
                                        "type": "boolean"
                                    },
                                    "active_streams": {
                                        "type": "integer"
                                    },
                                    "streams_by_playlist": {
                                        "type": "array",
                                        "items": {
                                            "type": "object",
                                            "properties": {
                                                "playlist_uuid": {
                                                    "type": "string"
                                                },
                                                "playlist_name": {
                                                    "type": "string"
                                                },
                                                "active_count": {
                                                    "type": "integer"
                                                }
                                            },
                                            "required": [
                                                "playlist_uuid",
                                                "playlist_name",
                                                "active_count"
                                            ]
                                        }
                                    },
                                    "proxy_info": {
                                        "type": [
                                            "array",
                                            "null"
                                        ],
                                        "items": {}
                                    },
                                    "health": {
                                        "type": "string"
                                    }
                                },
                                "required": [
                                    "proxy_enabled",
                                    "mode",
                                    "proxy_url",
                                    "using_failover_resolver",
                                    "active_streams",
                                    "streams_by_playlist",
                                    "proxy_info",
                                    "health"
                                ]
                            }
                        }
                    }
                },
                "401": {
                    "$ref": "#/components/responses/AuthenticationException"
                }
            })),
        Doc::new("get", "/proxy/streams/active", "proxy.streams", "Proxy")
            .summary("Get proxy streams information")
            .description("Returns detailed information about all active streams from the m3u-proxy,\nincluding client connections, bandwidth usage, and stream metadata.")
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
                                    "streams": {
                                        "type": "array",
                                        "items": {
                                            "type": "object",
                                            "properties": {
                                                "stream_id": {
                                                    "type": "string"
                                                },
                                                "source_url": {
                                                    "type": "string"
                                                },
                                                "current_url": {
                                                    "type": "string"
                                                },
                                                "format": {
                                                    "type": "string"
                                                },
                                                "status": {
                                                    "type": "string"
                                                },
                                                "client_count": {
                                                    "type": "integer"
                                                },
                                                "bandwidth_kbps": {
                                                    "type": "number"
                                                },
                                                "bytes_transferred": {
                                                    "type": "string"
                                                },
                                                "uptime": {
                                                    "type": "string"
                                                },
                                                "started_at": {
                                                    "type": "string"
                                                },
                                                "process_running": {
                                                    "type": "boolean"
                                                },
                                                "model": {
                                                    "type": "object",
                                                    "properties": {
                                                        "type": {
                                                            "type": "string"
                                                        },
                                                        "id": {
                                                            "type": [
                                                                "integer",
                                                                "string"
                                                            ]
                                                        },
                                                        "title": {
                                                            "type": "string"
                                                        },
                                                        "logo": {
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
                                                        "playlist_uuid": {
                                                            "type": [
                                                                "string",
                                                                "null"
                                                            ]
                                                        }
                                                    }
                                                },
                                                "clients": {
                                                    "type": "array",
                                                    "items": {
                                                        "type": "object",
                                                        "properties": {
                                                            "ip": {
                                                                "type": "string"
                                                            },
                                                            "username": {
                                                                "type": [
                                                                    "string",
                                                                    "null"
                                                                ]
                                                            },
                                                            "connected_at": {
                                                                "type": "string"
                                                            },
                                                            "duration": {
                                                                "type": "string"
                                                            },
                                                            "bytes_received": {
                                                                "type": "string"
                                                            },
                                                            "bandwidth": {
                                                                "type": "string"
                                                            },
                                                            "is_active": {
                                                                "type": "boolean"
                                                            }
                                                        },
                                                        "required": [
                                                            "ip",
                                                            "username",
                                                            "connected_at",
                                                            "duration",
                                                            "bytes_received",
                                                            "bandwidth",
                                                            "is_active"
                                                        ]
                                                    }
                                                },
                                                "has_failover": {
                                                    "type": "boolean"
                                                },
                                                "error_count": {
                                                    "type": "integer"
                                                },
                                                "segments_served": {
                                                    "type": "integer"
                                                },
                                                "transcoding": {
                                                    "type": "boolean"
                                                },
                                                "transcoding_format": {
                                                    "type": [
                                                        "string",
                                                        "null"
                                                    ]
                                                },
                                                "failover_urls": {
                                                    "type": "array",
                                                    "items": {
                                                        "type": "string"
                                                    }
                                                },
                                                "failover_resolver_url": {
                                                    "type": [
                                                        "string",
                                                        "null"
                                                    ]
                                                },
                                                "current_failover_index": {
                                                    "type": "integer"
                                                },
                                                "failover_attempts": {
                                                    "type": "integer"
                                                },
                                                "last_failover_time": {
                                                    "type": [
                                                        "string",
                                                        "null"
                                                    ]
                                                },
                                                "using_failover": {
                                                    "type": "boolean"
                                                }
                                            },
                                            "required": [
                                                "stream_id",
                                                "source_url",
                                                "current_url",
                                                "format",
                                                "status",
                                                "client_count",
                                                "bandwidth_kbps",
                                                "bytes_transferred",
                                                "uptime",
                                                "started_at",
                                                "process_running",
                                                "model",
                                                "clients",
                                                "has_failover",
                                                "error_count",
                                                "segments_served",
                                                "transcoding",
                                                "transcoding_format",
                                                "failover_urls",
                                                "failover_resolver_url",
                                                "current_failover_index",
                                                "failover_attempts",
                                                "last_failover_time",
                                                "using_failover"
                                            ]
                                        }
                                    },
                                    "globalStats": {
                                        "type": "object",
                                        "properties": {
                                            "total_streams": {
                                                "type": "integer"
                                            },
                                            "active_streams": {
                                                "type": "integer"
                                            },
                                            "total_clients": {
                                                "type": "integer"
                                            },
                                            "total_bandwidth_kbps": {
                                                "type": "number"
                                            },
                                            "avg_clients_per_stream": {
                                                "type": "string"
                                            }
                                        },
                                        "required": [
                                            "total_streams",
                                            "active_streams",
                                            "total_clients",
                                            "total_bandwidth_kbps",
                                            "avg_clients_per_stream"
                                        ]
                                    },
                                    "systemStats": {
                                        "type": "array",
                                        "items": {}
                                    }
                                },
                                "required": [
                                    "success",
                                    "streams",
                                    "globalStats",
                                    "systemStats"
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
