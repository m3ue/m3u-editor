//! A merged playlist's create and edit pages (`CreateAction` and `EditMergedPlaylist`): the form
//! the custom playlists share (`combined::form`), and on edit its source playlists below it.

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel_rust_wayfinder::Page;

use super::super::combined::{self, Kind};
use super::KIND;
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::{Action, Form, Icon, Table, TableQuery, toast};
use crate::models::User;
use crate::support::lang;

/// The create and edit page.
#[derive(Page)]
#[page("merged-playlists/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
    /// The source playlists (none while creating).
    table: Option<Table>,
}

pub async fn create(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    let playlist = combined::blank(&user);
    Ok(Edit {
        title: lang::trans("New merged playlist", &[]),
        actions: Vec::new(),
        form: combined::form(KIND, &playlist, &user, (Vec::new(), Vec::new())).await?,
        table: None,
    }
    .render())
}

/// Create it, then on to its edit page (`successRedirectUrl()`).
pub async fn store(Authenticated(user): Authenticated<User>, request: Request) -> laravel::Result<Redirect> {
    let blank = combined::blank(&user);
    let prepared = combined::prepare(KIND, &user, &blank, &request).await?;
    let id = combined::create(KIND, &prepared.after, fresh_timestamp().await?).await?;
    toast("success", "Created", None)?;
    Ok(Redirect::to(format!("{}/{id}/edit", KIND.path())))
}

pub async fn edit(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let playlist = combined::find(KIND, &user, id).await?;
    Ok(Edit {
        title: playlist.name.clone(),
        actions: vec![
            Action::visit("view", "View Playlist", format!("{}/{id}", KIND.path())).icon(Icon::Eye),
            Action::delete("delete", "Delete", format!("{}/{id}?to=index", KIND.path()))
                .icon(Icon::Trash2)
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
        ],
        form: combined::form(KIND, &playlist, &user, (Vec::new(), Vec::new())).await?,
        table: Some(super::sources::table(&playlist, &query).await?),
    }
    .render())
}

pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<Redirect> {
    let before = combined::find(KIND, &user, id).await?;
    let combined::Prepared {
        after,
        assigned_auth_ids,
        tabs,
    } = combined::prepare(KIND, &user, &before, &request).await?;
    let now = fresh_timestamp().await?;
    combined::assign_auths(KIND, &before, assigned_auth_ids, now).await?;
    let root = crate::http::base_url::root_url(&request);
    combined::save(KIND, &before, &after, &root, now).await?;
    // `afterSave()`'s DVR and request settings
    tabs.save(Kind::Merged.owner(id), before.user_id, &user, now).await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}
