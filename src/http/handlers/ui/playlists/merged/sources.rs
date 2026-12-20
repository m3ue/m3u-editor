//! A merged playlist's source playlists (`PlaylistsRelationManager`): each with the content it
//! contributes (the pivot's content type toggles), attached, edited and detached here.

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::validation::invalid;

use super::super::combined::{self, CombinedPlaylist};
use super::KIND;
use crate::http::handlers::ui::resource::list::{Selected, since, status_label};
use crate::http::handlers::ui::resource::{self, Action, Column, Field, Icon, Row, Table, TableQuery, Tone, toast};
use crate::models::{Playlist, User};
use crate::support::lang;
use crate::support::settings::GeneralSettings;

/// Adds a form's fields to an action.
trait WithFields {
    fn fields_from(self, fields: Vec<Field>) -> Self;
}

impl WithFields for Action {
    fn fields_from(self, fields: Vec<Field>) -> Self {
        fields.into_iter().fold(self, Action::field)
    }
}

/// A source's pivot row.
#[derive(db::FromRow)]
struct Pivot {
    playlist_id: i64,
    include_live: bool,
    include_vod: bool,
    include_series: bool,
    only_unmatched: bool,
}

async fn pivots(merged_playlist_id: i64) -> laravel::Result<Vec<Pivot>> {
    db::table("merged_playlist_playlist")
        .filter(col("merged_playlist_id").eq(merged_playlist_id))
        .get::<Pivot>()
        .await
}

/// The pivot toggles (`contentTypeToggles()`).
fn content_type_fields() -> Vec<Field> {
    vec![
        Field::toggle("include_live", "Include Live Channels").on(),
        Field::toggle("include_vod", "Include VOD").on(),
        Field::toggle("include_series", "Include Series").on(),
        Field::toggle("only_unmatched", "Only items not already provided by another playlist").help(
            "For media server sources: hide titles another playlist in this merge already serves through \"Prefer media server sources\".",
        ),
    ]
}

/// The relation's table.
pub(super) async fn table(merged: &CombinedPlaylist, query: &TableQuery) -> laravel::Result<Table> {
    let pivots = pivots(merged.id).await?;
    let records = Playlist::query()
        .filter(Playlist::id.is_in(pivots.iter().map(|pivot| pivot.playlist_id).collect::<Vec<_>>()))
        .with_count((
            Playlist::groups,
            Playlist::series,
            Playlist::enabled_series,
            Playlist::live_channels,
            Playlist::enabled_live_channels,
            Playlist::vod_channels,
            Playlist::enabled_vod_channels,
        ));
    let (playlists, sort, pagination) =
        resource::paginate(records, query, &["name"], &["name", "status", "synced"], "id").await?;
    let timezone = GeneralSettings::load().await?.timezone();
    let now = Timestamp::now();
    let excluded = lang::trans("Excluded from merge", &[]);
    let enabled = |count: u64| lang::trans("Enabled: :count", &[("count", &count)]);
    let mut rows = Vec::with_capacity(playlists.len());
    for playlist in playlists {
        let Some(pivot) = pivots.iter().find(|pivot| pivot.playlist_id == playlist.id) else {
            continue;
        };
        let mut row = Row::new(playlist.id.to_string())
            .cell("name", playlist.name.clone())
            .cell("groups_count", playlist.groups.count());
        for (column, included, count, enabled_count) in [
            (
                "live_channels_count",
                pivot.include_live,
                playlist.live_channels.count(),
                playlist.enabled_live_channels.count(),
            ),
            (
                "vod_channels_count",
                pivot.include_vod,
                playlist.vod_channels.count(),
                playlist.enabled_vod_channels.count(),
            ),
            (
                "series_count",
                pivot.include_series,
                playlist.series.count(),
                playlist.enabled_series.count(),
            ),
        ] {
            row = if included {
                row.cell(column, count).description(column, enabled(enabled_count))
            } else {
                row.cell(column, 0).description(column, excluded.clone())
            };
        }
        rows.push(
            row.cell("status", status_label(&playlist.status))
                .cell("synced", playlist.synced.map(|at| since(at, now, &timezone)))
                .value("include_live", pivot.include_live)
                .value("include_vod", pivot.include_vod)
                .value("include_series", pivot.include_series)
                .value("only_unmatched", pivot.only_unmatched)
                .action(
                    Action::put(
                        "content_types",
                        "Content Types",
                        format!("/merged-playlists/{}/playlists/{{key}}", merged.id),
                    )
                    .icon(Icon::Pencil)
                    .icon_only()
                    .confirm(
                        &lang::trans("Edit content types for :name", &[("name", &playlist.name)]),
                        None,
                        "Save changes",
                    )
                    .fields_from(content_type_fields()),
                ),
        );
    }

    // `recordSelectOptionsQuery()`: the owner's playlists, by name, less those attached
    let attachable: Vec<(String, String)> = Playlist::query()
        .filter(
            Playlist::user_id.eq(merged.user_id)
                & Playlist::id.is_not_in(pivots.iter().map(|pivot| pivot.playlist_id).collect::<Vec<_>>()),
        )
        .order_by(Playlist::name.asc())
        .get()
        .await?
        .into_iter()
        .map(|playlist| (playlist.id.to_string(), playlist.name))
        .collect();
    let base = format!("/merged-playlists/{}/playlists", merged.id);
    let mut attach_fields = vec![Field::select("playlist_id", "Playlist", attachable).required()];
    attach_fields.extend(content_type_fields());
    Ok(Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("name", "Name").sortable(),
            Column::text("groups_count", "Groups"),
            Column::text("live_channels_count", "Live"),
            Column::text("vod_channels_count", "VOD"),
            Column::text("series_count", "Series"),
            Column::badge("status", "Status").sortable().colors(&[
                ("Pending", Tone::Gray),
                ("Processing", Tone::Warning),
                ("Completed", Tone::Success),
                ("Failed", Tone::Danger),
                ("Cancelled", Tone::Gray),
            ]),
            Column::text("synced", "Last Synced").sortable(),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::post("attach", "Attach", base.clone())
                .icon(Icon::Link)
                .confirm("Attach Playlist", None, "Attach")
                .fields_from(attach_fields),
        ],
        row_actions: vec![
            Action::delete("detach", "Detach", format!("{base}/{{key}}"))
                .icon(Icon::CircleX)
                .icon_only()
                .confirm("Detach", Some("Are you sure you would like to do this?"), "Detach"),
            Action::put("content_types", "Content Types", format!("{base}/{{key}}"))
                .icon(Icon::Pencil)
                .icon_only()
                .fields_from(content_type_fields()),
        ],
        bulk_actions: vec![
            Action::delete("detach", "Detach selected", base)
                .icon(Icon::CircleX)
                .confirm(
                    "Detach selected",
                    Some("Are you sure you would like to do this?"),
                    "Detach",
                ),
        ],
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: lang::trans("No playlists", &[]),
    }
    .offer_every_row_action())
}

/// The pivot toggles a form sends (`contentTypeToggles()`' defaults when one isn't).
#[laravel::input]
#[validate(authenticated)]
pub struct ContentTypes {
    include_live: Option<bool>,
    include_vod: Option<bool>,
    include_series: Option<bool>,
    only_unmatched: Option<bool>,
}

impl ContentTypes {
    fn values(&self) -> Values {
        pivot_values(
            self.include_live,
            self.include_vod,
            self.include_series,
            self.only_unmatched,
        )
    }
}

fn pivot_values(live: Option<bool>, vod: Option<bool>, series: Option<bool>, unmatched: Option<bool>) -> Values {
    Values::new()
        .set("include_live", live.unwrap_or(true))
        .set("include_vod", vod.unwrap_or(true))
        .set("include_series", series.unwrap_or(true))
        .set("only_unmatched", unmatched.unwrap_or(false))
}

#[laravel::input]
#[validate(authenticated)]
pub struct Attach {
    #[validate(required, label = "Playlist")]
    playlist_id: Option<String>,
    include_live: Option<bool>,
    include_vod: Option<bool>,
    include_series: Option<bool>,
    only_unmatched: Option<bool>,
}

/// "Attach" (`AttachAction`): one of the owner's playlists not attached yet.
pub async fn attach(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Attach>,
) -> laravel::Result<Redirect> {
    let merged = combined::find(KIND, &user, id).await?;
    let playlist_id = input.playlist_id.as_deref().and_then(|id| id.parse::<i64>().ok());
    let attachable = match playlist_id {
        Some(playlist_id) => {
            Playlist::query()
                .filter(Playlist::id.eq(playlist_id) & Playlist::user_id.eq(merged.user_id))
                .exists()
                .await?
                && !pivots(merged.id)
                    .await?
                    .iter()
                    .any(|pivot| pivot.playlist_id == playlist_id)
        }
        None => false,
    };
    let Some(playlist_id) = playlist_id.filter(|_| attachable) else {
        invalid!(playlist_id => lang::trans("The selected :attribute is invalid.", &[("attribute", &lang::trans("Playlist", &[]))]));
    };
    db::table("merged_playlist_playlist")
        .insert(
            pivot_values(
                input.include_live,
                input.include_vod,
                input.include_series,
                input.only_unmatched,
            )
            .set("merged_playlist_id", merged.id)
            .set("playlist_id", playlist_id),
        )
        .await?;
    toast("success", "Attached", None)?;
    Ok(Redirect::back())
}

/// "Content Types": the source's pivot toggles (`updateExistingPivot()`).
pub async fn content_types(
    Authenticated(user): Authenticated<User>,
    Params((id, playlist_id)): Params<(i64, i64)>,
    Valid(input): Valid<ContentTypes>,
) -> laravel::Result<Redirect> {
    let merged = combined::find(KIND, &user, id).await?;
    db::table("merged_playlist_playlist")
        .filter(col("merged_playlist_id").eq(merged.id) & col("playlist_id").eq(playlist_id))
        .update(input.values())
        .await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

pub async fn detach(
    Authenticated(user): Authenticated<User>,
    Params((id, playlist_id)): Params<(i64, i64)>,
) -> laravel::Result<Redirect> {
    let merged = combined::find(KIND, &user, id).await?;
    detach_ids(merged.id, vec![playlist_id]).await?;
    toast("success", "Detached", None)?;
    Ok(Redirect::back())
}

pub async fn detach_selected(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let merged = combined::find(KIND, &user, id).await?;
    detach_ids(
        merged.id,
        input.keys.iter().filter_map(|key| key.parse().ok()).collect(),
    )
    .await?;
    toast("success", "Detached", None)?;
    Ok(Redirect::back())
}

async fn detach_ids(merged_playlist_id: i64, playlist_ids: Vec<i64>) -> laravel::Result<()> {
    db::table("merged_playlist_playlist")
        .filter(col("merged_playlist_id").eq(merged_playlist_id) & col("playlist_id").is_in(playlist_ids))
        .delete()
        .await?;
    Ok(())
}
