//! The Channels table's actions (`App\Panel\Channels\...`).

use laravel::db::{Condition, Expr, IntoExpr, Values};
use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::json;

use super::super::response::php_json;
use super::{Boolean, Call, Numeric, Size, request_job};
use crate::models::Channel;
use crate::playlist::output::epg;

/// A selection and the one column to set on it (`UpdateChannels`).
#[laravel::input]
#[validate(anyone)]
struct Update {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[validate(
        required,
        nested,
        allowed_keys(
            "enabled",
            "epg_map_enabled",
            "can_merge",
            "probe_enabled",
            "logo_type",
            "logo",
            "aed_profile_id",
            "shift",
            "tvg_shift",
            "stream_id_custom",
            "tvg_type",
            "stream_profile_id",
        ),
        Size(1)
    )]
    values: Columns,
    #[serde(default)]
    #[validate(Boolean)]
    overwrite: bool,
}

/// `UpdateChannels::COLUMNS`: the columns a bulk update may set, each with its rules.
#[laravel::input]
#[validate(anyone)]
struct Columns {
    #[validate(Boolean)]
    enabled: Sometimes<bool>,
    #[validate(Boolean)]
    epg_map_enabled: Sometimes<bool>,
    #[validate(Boolean)]
    can_merge: Sometimes<bool>,
    #[validate(Boolean)]
    probe_enabled: Sometimes<bool>,
    #[validate(one_of("channel", "epg"))]
    logo_type: Sometimes<String>,
    #[validate(string)]
    logo: Sometimes<Option<String>>,
    aed_profile_id: Sometimes<Option<i64>>,
    #[validate(min_value(0))]
    shift: Sometimes<i64>,
    #[validate(Numeric)]
    tvg_shift: Sometimes<String>,
    #[validate(string, max_length(255))]
    stream_id_custom: Sometimes<Option<String>>,
    #[validate(string, max_length(255))]
    tvg_type: Sometimes<Option<String>>,
    stream_profile_id: Sometimes<Option<i64>>,
}

/// The column an update sets, its value as the column stores it (`stored()`), and the
/// channels of the selection it skips (`scope()`).
struct Change {
    column: &'static str,
    value: Expr,
    scope: Option<Condition>,
}

impl Change {
    fn set(column: &'static str, value: impl IntoExpr) -> Self {
        Self {
            column,
            value: value.into_expr(),
            scope: None,
        }
    }

    fn only(self, scope: impl Into<Option<Condition>>) -> Self {
        Self {
            scope: scope.into(),
            ..self
        }
    }
}

impl Columns {
    fn change(self, overwrite: bool) -> Option<Change> {
        use Sometimes::Present;

        // The columns their Filament action saved model by model only change where they differ
        let differs = |column: &'static str, value: bool| laravel::db::col(column).ne(value);
        let not_aio_managed = || Channel::aio_integration_id.is_null();
        Some(if let Present(value) = self.enabled {
            Change::set("enabled", value)
        } else if let Present(value) = self.epg_map_enabled {
            Change::set("epg_map_enabled", value).only(differs("epg_map_enabled", value))
        } else if let Present(value) = self.can_merge {
            Change::set("can_merge", value).only(if value {
                not_aio_managed()
            } else {
                differs("can_merge", value)
            })
        } else if let Present(value) = self.probe_enabled {
            Change::set("probe_enabled", value).only(value.then(not_aio_managed))
        } else if let Present(value) = self.logo_type {
            Change::set("logo_type", value)
        } else if let Present(value) = self.logo {
            Change::set("logo", value.filter(|logo| !php_empty(logo)))
        } else if let Present(value) = self.aed_profile_id {
            Change::set("aed_profile_id", value)
        } else if let Present(value) = self.shift {
            Change::set("shift", value)
        } else if let Present(value) = self.tvg_shift {
            Change::set("tvg_shift", value)
        } else if let Present(value) = self.stream_id_custom {
            Change::set("stream_id_custom", trimmed_or_null(value))
        } else if let Present(value) = self.tvg_type {
            Change::set("tvg_type", trimmed_or_null(value))
        } else if let Present(value) = self.stream_profile_id {
            Change::set("stream_profile_id", value.filter(|id| *id != 0))
                .only((!overwrite).then(|| Channel::stream_profile_id.is_null()))
        } else {
            return None;
        })
    }
}

/// PHP's `empty()` on a string: `""` and `"0"`.
fn php_empty(text: &str) -> bool {
    text.is_empty() || text == "0"
}

/// `trim((string) $value) ?: null`.
fn trimmed_or_null(value: Option<String>) -> Option<String> {
    let value = value?;
    let trimmed = value.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B']);
    (!php_empty(trimmed)).then(|| trimmed.to_owned())
}

/// `channels/update` (`UpdateChannels`): sets one column on every selected channel, 100 ids
/// at a time, then the side effects its Filament action had: an AED profile clears the EPG
/// caches of the channels' playlists, and enabling or disabling queues a Plex DVR sync.
pub(super) async fn update(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Update = call.input().await?;
    let channels = || Channel::query().filter(Channel::is_aio_failover_clone.eq(false));
    call.owned(
        channels(),
        Channel::id,
        Channel::user_id,
        &input.ids,
        "Channel not found.",
    )
    .await?;
    let enabled = input.values.enabled.present().copied();
    let Some(change) = input.values.change(input.overwrite) else {
        return Err(super::hand_back());
    };

    let now = call.fresh_timestamp();
    let mut updated = 0;
    for chunk in input.ids.chunks(100) {
        let mut query = channels().filter(Channel::id.is_in(chunk.iter().copied()));
        if let Some(scope) = &change.scope {
            query = query.filter(scope.clone());
        }
        updated += query
            .update_values(
                Values::new()
                    .set(change.column, change.value.clone())
                    .set("updated_at", now),
            )
            .await?;
        if change.column == "aed_profile_id" {
            // A query update skips the Channel::updated cache clear
            epg::clear_cache_for_channel_ids(chunk).await?;
        }
    }

    if let Some(enabled) = enabled {
        let trigger = if enabled {
            "channel_bulk_enable"
        } else {
            "channel_bulk_disable"
        };
        request_job("plex_dvr_sync", json!({ "trigger": trigger })).await?;
    }
    Ok(php_json(200, &json!({ "updated": updated })))
}

#[cfg(test)]
mod tests {
    use laravel::Application;
    use laravel::config::Env;
    use laravel::routing::Router;
    use laravel::testing::MakesHttpRequests;
    use laravel::validation::Valid;
    use serde_json::json;

    use super::Update;

    #[tokio::test]
    async fn decodes_one_column() {
        let app = Application::configure()
            .replace_env(Env::default())
            .with_routing(|routing, _| {
                routing.api(|route: &mut Router| {
                    route.post("/update", |Valid(_input): Valid<Update>| async { "ok" });
                });
            })
            .create();
        for values in [
            json!({"enabled": true}),
            json!({"shift": "2"}),
            json!({"tvg_type": "  movie\t"}),
            json!({"probe_enabled": 1}),
        ] {
            app.post("/api/update")
                .json(json!({"ids": [1, 2], "values": values}))
                .await
                .assert_ok();
        }
        for values in [
            json!({}),
            json!({"enabled": true, "shift": 1}),
            json!({"title": "x"}),
            json!({"enabled": "yes"}),
        ] {
            app.post("/api/update")
                .json(json!({"ids": [1, 2], "values": values}))
                .await
                .assert_status(422);
        }
    }
}
