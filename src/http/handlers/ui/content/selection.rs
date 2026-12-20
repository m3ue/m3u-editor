//! Select all on the content tables (`Table::select_all`, Filament's select all across pages):
//! the Live Channels, VOD and Series lists, in every scope they're drawn in (a group's or
//! category's page, a custom playlist's tabs, a media server's, the Easy Editor), publish which
//! rows they list as a `Scope`, and their bulk actions rebuild that list's query from it and the
//! table's query values (`list::Selection`) to find the rows they act on.

use laravel::db::{self, col};
use laravel::http::middleware::Timeout;
use laravel::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::custom_playlist::{CustomScope, Members};
use super::{channels, series, vods};
use crate::http::handlers::ui::resource::list::Selection;
use crate::models::{Channel, Series, User};

/// How long a bulk action that may take a selection runs: updating a provider's every channel
/// rewrites each row's ~25 index entries, which on slow hardware takes longer than the default 30
/// seconds, and a request stopped then has applied only its first batches.
pub(in crate::http::handlers::ui) fn timeout() -> Timeout {
    Timeout::after(10.minutes())
}

/// Which list a table is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::http::handlers::ui) enum List {
    #[default]
    Live,
    Vod,
    Series,
}

/// Which rows a table lists: its list, and the group, category, media server playlist,
/// AIOStreams titles or custom playlist it's scoped to.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(in crate::http::handlers::ui) struct Scope {
    list: List,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    category: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    playlist: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    aio: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    custom_playlist: Option<i64>,
}

impl Scope {
    fn value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// A Live Channels table's: a group's, a custom playlist's, else the playlist tabs'.
    pub(in crate::http::handlers::ui::content) fn live(group: Option<i64>, custom: Option<&CustomScope>) -> Value {
        Self {
            list: List::Live,
            group,
            custom_playlist: custom.map(|scope| scope.id),
            ..Self::default()
        }
        .value()
    }

    /// A VOD table's.
    pub(in crate::http::handlers::ui::content) fn vod(listed: &vods::Listed<'_>) -> Value {
        Self {
            list: List::Vod,
            group: listed.group,
            playlist: listed.playlist,
            aio: listed.aio,
            custom_playlist: listed.custom.map(|scope| scope.id),
            ..Self::default()
        }
        .value()
    }

    /// A Series table's.
    pub(in crate::http::handlers::ui::content) fn series(listed: &series::Listed<'_>) -> Value {
        Self {
            list: List::Series,
            category: listed.category,
            playlist: listed.playlist,
            aio: listed.aio,
            custom_playlist: listed.custom.map(|scope| scope.id),
            ..Self::default()
        }
        .value()
    }
}

/// The user's custom playlist the scope names, as its table scoped it, else a 404.
async fn custom(user: &User, id: Option<i64>, members: Members) -> laravel::Result<Option<CustomScope>> {
    let Some(id) = id else {
        return Ok(None);
    };
    let uuid: String = db::table("custom_playlists")
        .filter(col("id").eq(id))
        .filter(col("user_id").eq(user.id))
        .value("uuid")
        .await?
        .or_abort(404)?;
    Ok(Some(CustomScope { id, uuid, members }))
}

/// The channels (live or VOD) a Select all picked: the table's query as it runs now, less the
/// rows unticked since. Ids only, so a selection of a whole provider stays light.
pub(in crate::http::handlers::ui) async fn channel_ids(
    user: &User,
    selection: &Selection,
) -> laravel::Result<Vec<i64>> {
    let scope: Scope = selection.scope()?;
    let records = match scope.list {
        List::Live => {
            let query: channels::ChannelQuery = selection.query()?;
            let custom = custom(user, scope.custom_playlist, Members::Live).await?;
            let tab = query.active_tab().unwrap_or("all").to_owned();
            channels::matching(user, &query, scope.group, custom.as_ref(), &tab)
        }
        List::Vod => {
            let query: vods::VodQuery = selection.query()?;
            let custom = custom(user, scope.custom_playlist, Members::Vod).await?;
            let tab = query.active_tab().unwrap_or("all").to_owned();
            let listed = vods::Listed {
                group: scope.group,
                playlist: scope.playlist,
                aio: scope.aio,
                custom: custom.as_ref(),
            };
            vods::matching(user, &query, &listed, &tab)
        }
        List::Series => {
            laravel::validation::invalid!(selection => crate::support::lang::get("The selection is invalid."))
        }
    };
    records
        .unordered()
        .filter(Channel::id.is_not_in(selection.except()))
        .order_by(Channel::id.asc())
        .pluck(Channel::id)
        .await
}

/// The series a Select all picked (`channel_ids`).
pub(in crate::http::handlers::ui) async fn series_ids(user: &User, selection: &Selection) -> laravel::Result<Vec<i64>> {
    let scope: Scope = selection.scope()?;
    if scope.list != List::Series {
        laravel::validation::invalid!(selection => crate::support::lang::get("The selection is invalid."));
    }
    let query: series::SeriesQuery = selection.query()?;
    let custom = custom(user, scope.custom_playlist, Members::Series).await?;
    let tab = query.active_tab().unwrap_or("all").to_owned();
    let listed = series::Listed {
        category: scope.category,
        playlist: scope.playlist,
        aio: scope.aio,
        custom: custom.as_ref(),
    };
    series::matching(user, &query, &listed, &tab)
        .unordered()
        .filter(Series::id.is_not_in(selection.except()))
        .order_by(Series::id.asc())
        .pluck(Series::id)
        .await
}

/// The list a selection is from, for the bulk handlers the Live Channels and VOD tables share.
pub(in crate::http::handlers::ui) fn list(selection: &Selection) -> laravel::Result<List> {
    Ok(selection.scope::<Scope>()?.list)
}
