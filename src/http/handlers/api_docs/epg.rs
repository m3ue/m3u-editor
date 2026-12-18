//! The EPG operations.

use serde_json::json;

use super::Doc;

pub(super) fn operations() -> Vec<Doc> {
    vec![
        Doc::new("get", "/epg/{uuid}/sync", "epg.sync", "EPG")
            .summary("Sync the selected EPG")
            .description("Use the `uuid` parameter to select the EPG to refresh.\nYou can find the EPG UUID by using the `User > Get your EPGs` endpoint.")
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
                    "description": "If true, will force a refresh of the EPG, ignoring any scheduling. Default is true.",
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
                                        "const": "EPG is currently being synced..."
                                    }
                                },
                                "required": [
                                    "message"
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
