//! A source's failover review: the links from its channels to ones they no longer match
//! (`crate::playlist::failover_review`), each kept as the user's own or removed.

use std::collections::HashMap;

use laravel::auth::Authenticated;
use laravel::db::{Builder, col};
use laravel::lang;
use laravel::prelude::*;
use serde_json::json;

use super::find;
use super::syncs::{SyncList, back_to_playlist, source_crumb};
use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp};
use crate::http::handlers::ui::resource::{self, Action, Column, Icon, Row, Table, TableQuery, TableTab, Tone, toast};
use crate::models::{Channel, ChannelFailover, Playlist, User};
use crate::playlist::failover_review;
use crate::support::strings;

pub(in crate::http::handlers::ui::playlists) fn routes(route: &mut Router) {
    route.get("/playlists/{record}/failover-review", index);
    route.post("/playlists/{record}/failover-review/keep", keep_selected);
    route.delete("/playlists/{record}/failover-review", remove_selected);
    route.post("/playlists/{record}/failover-review/{link}/keep", keep);
    route.delete("/playlists/{record}/failover-review/{link}", remove);
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct ReviewQuery {
    search: Option<String>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    #[serde(rename = "activeTab")]
    active_tab: Option<String>,
}

impl ReviewQuery {
    fn vod(&self) -> bool {
        self.active_tab.as_deref() == Some("vod")
    }

    /// The tab's links, whose channel or failover the search names.
    fn links(&self, playlist: &Playlist) -> Builder<ChannelFailover> {
        let links = failover_review::links(playlist.id, self.vod());
        let Some(search) = self
            .search
            .as_deref()
            .map(str::trim)
            .filter(|search| !search.is_empty())
        else {
            return links;
        };
        let named = || {
            Channel::query()
                .filter(Channel::user_id.eq(playlist.user_id))
                .filter(
                    col("title").contains(search)
                        | col("title_custom").contains(search)
                        | col("stream_id").contains(search)
                        | col("stream_id_custom").contains(search),
                )
                .select_column(Channel::id)
        };
        links.filter(ChannelFailover::channel_id.is_in(named()) | ChannelFailover::channel_failover_id.is_in(named()))
    }
}

/// `$custom ?: $value`.
fn filled<'a>(custom: &'a Option<String>, value: &'a Option<String>) -> &'a str {
    custom
        .as_deref()
        .filter(|custom| !strings::falsy(custom))
        .or(value.as_deref())
        .unwrap_or_default()
}

/// The source's links to review, live or VOD.
pub async fn index(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<ReviewQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let playlist = find(&user, id).await?;
    let live = failover_review::links(playlist.id, false).count().await? as i64;
    let vod = failover_review::links(playlist.id, true).count().await? as i64;
    let (links, _, pagination) = resource::paginate(
        query.links(&playlist).order_by(ChannelFailover::channel_id.asc()),
        &TableQuery {
            page: query.page,
            ..TableQuery::default()
        },
        &[],
        &[],
        "id",
    )
    .await?;

    let ids: Vec<i64> = links
        .iter()
        .flat_map(|link| [link.channel_id, link.channel_failover_id])
        .collect();
    let channels: HashMap<i64, Channel> = Channel::query()
        .with(Channel::playlist)
        .filter(Channel::id.is_in(ids))
        .get()
        .await?
        .into_iter()
        .map(|channel| (channel.id, channel))
        .collect();
    let kind = if query.vod() { "vods" } else { "channels" };
    let rows = links
        .iter()
        .map(|link| {
            let mut row = Row::new(link.id.to_string())
                .cell(
                    "origin",
                    if link.origin_unknown {
                        lang::get!("Unknown")
                    } else {
                        lang::get!("Auto-merge")
                    },
                )
                .actions(&["keep", "remove"]);
            for (name, id) in [("channel", link.channel_id), ("failover", link.channel_failover_id)] {
                let Some(channel) = channels.get(&id) else { continue };
                let stream_id = filled(&channel.stream_id_custom, &channel.stream_id);
                row = row
                    .cell(name, filled(&channel.title_custom, &channel.title))
                    .url(name, format!("/{kind}/{id}/edit"))
                    .description(
                        name,
                        if stream_id.is_empty() {
                            lang::get!("No stream ID")
                        } else {
                            stream_id.to_owned()
                        },
                    );
                if name == "failover" {
                    row = row.cell(
                        "source",
                        channel.playlist.as_ref().map(|playlist| playlist.name.clone()),
                    );
                }
            }
            row
        })
        .collect();

    let base = format!("/playlists/{}/failover-review", playlist.id);
    let table = Table {
        tabs: vec![
            TableTab::new("live", "Live", Some(Icon::Tv), Some(live)),
            TableTab::new("vod", "VOD", Some(Icon::Film), Some(vod)),
        ],
        active_tab: Some(if query.vod() { "vod" } else { "live" }.to_owned()),
        columns: vec![
            Column::link("channel", "Channel"),
            Column::link("failover", "Failover"),
            Column::text("source", "Failover source").toggleable(),
            Column::badge("origin", "Made by")
                .colors(&[("*", Tone::Gray)])
                .toggleable(),
        ],
        rows,
        search: query.search.clone(),
        searchable: true,
        sort: None,
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![
            Action::post("keep", "Keep", format!("{base}/{{key}}/keep")).icon(Icon::Check),
            Action::delete("remove", "Remove", format!("{base}/{{key}}"))
                .icon(Icon::Unlink)
                .confirm("Remove failover", Some(REMOVE_HELP), "Remove"),
        ],
        bulk_actions: vec![
            Action::post("keep", "Keep selected", format!("{base}/keep")).icon(Icon::Check),
            Action::delete("remove", "Remove selected", base.clone())
                .icon(Icon::Unlink)
                .confirm("Remove failovers", Some(REMOVE_HELP), "Remove"),
        ],
        record_action: None,
        poll: None,
        select_all: Some(json!({"playlist": playlist.id})),
        filters: Vec::new(),
        empty: lang::get!("No failovers to review"),
    };
    Ok(SyncList {
        title: lang::get!("Review Failovers"),
        breadcrumbs: vec![source_crumb(&playlist)],
        actions: vec![back_to_playlist(&playlist)],
        table,
    }
    .render())
}

const REMOVE_HELP: &str = "Only the failover link is removed. Both channels stay as they are.";

/// One of the source's links to review.
fn one(playlist: &Playlist, id: i64) -> Builder<ChannelFailover> {
    ChannelFailover::query().filter(
        ChannelFailover::id.eq(id)
            & (ChannelFailover::id
                .is_in(failover_review::links(playlist.id, false).select_column(ChannelFailover::id))
                | ChannelFailover::id
                    .is_in(failover_review::links(playlist.id, true).select_column(ChannelFailover::id))),
    )
}

/// The selected ones, or with Select all, all of the table's but those unticked.
fn selected(playlist: &Playlist, input: &Selected) -> laravel::Result<Builder<ChannelFailover>> {
    if let Some(selection) = &input.selection {
        let links = selection.query::<ReviewQuery>()?.links(playlist);
        return Ok(links.filter(ChannelFailover::id.is_not_in(selection.except())));
    }
    let keys: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    let reviewed = |vod| failover_review::links(playlist.id, vod).select_column(ChannelFailover::id);
    Ok(ChannelFailover::query()
        .filter(ChannelFailover::id.is_in(keys))
        .filter(ChannelFailover::id.is_in(reviewed(false)) | ChannelFailover::id.is_in(reviewed(true))))
}

fn kept(count: u64) -> laravel::Result<Redirect> {
    let message = lang::choice!(count as i64, ":count failover kept.", ":count failovers kept.");
    toast("success", &message, None)?;
    Ok(Redirect::back())
}

fn removed(count: u64) -> laravel::Result<Redirect> {
    let message = lang::choice!(count as i64, ":count failover removed.", ":count failovers removed.");
    toast("success", &message, None)?;
    Ok(Redirect::back())
}

pub async fn keep(
    Authenticated(user): Authenticated<User>,
    Params((id, link)): Params<(i64, i64)>,
) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    kept(failover_review::keep(one(&playlist, link), fresh_timestamp().await?).await?)
}

pub async fn keep_selected(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    kept(failover_review::keep(selected(&playlist, &input)?, fresh_timestamp().await?).await?)
}

pub async fn remove(
    Authenticated(user): Authenticated<User>,
    Params((id, link)): Params<(i64, i64)>,
) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    removed(one(&playlist, link).delete().await?)
}

pub async fn remove_selected(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    removed(selected(&playlist, &input)?.delete().await?)
}
