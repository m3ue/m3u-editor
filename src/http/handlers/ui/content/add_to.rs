//! The "Add to" actions the content tables share: Add to Custom Playlist for whole groups or
//! categories (`PlaylistService::getAddToPlaylistSchema()` with `AddGroupsToCustomPlaylist`) and
//! Add to Bouquet (`getAddToBouquetSchema()` with `AddGroupsToBouquet`).

use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::{Value, json};

use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::{Action, Choice, Field, Icon, toast};
use crate::jobs::{AddGroupsToCustomPlaylist, AddItemsToCustomPlaylist};
use crate::models::{OutputCustomPlaylist, User};
use crate::playlist::bouquets::{self, Added, Named};
use crate::support::lang;

/// What a custom playlist add takes: whole groups (`channel` or `vod`) or series categories
/// (`series`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Channel,
    Vod,
    Series,
}

impl Item {
    /// The job's `type`.
    fn r#type(self) -> &'static str {
        match self {
            Self::Channel => "channel",
            Self::Vod => "vod",
            Self::Series => "series",
        }
    }

    fn series(self) -> bool {
        self == Self::Series
    }
}

/// The user's custom playlists (`CustomPlaylist::where(user_id)->pluck('name', 'id')`).
async fn custom_playlists(user: &User) -> laravel::Result<Vec<(String, String)>> {
    Ok(OutputCustomPlaylist::query()
        .filter(OutputCustomPlaylist::user_id.eq(user.id))
        .order_by(OutputCustomPlaylist::id.asc())
        .get()
        .await?
        .into_iter()
        .map(|playlist| (playlist.id.to_string(), playlist.name))
        .collect())
}

/// "Add to Custom Playlist", posting to `url`; its group (or category) select takes its options
/// from `categories_url`.
pub async fn custom_playlist_action(
    user: &User,
    url: impl Into<String>,
    categories_url: &str,
    item: Item,
    bulk: bool,
) -> laravel::Result<Action> {
    let (item_label, group) = if item.series() {
        ("series", "Category")
    } else {
        ("channel(s)", "Group")
    };
    let no_playlist = [("playlist", json!(""))];
    let modes = [
        ("select", format!("Select Existing {group}")),
        ("create", format!("Create New {group}")),
        ("original", format!("Use Original Item {group}")),
    ];
    Ok(Action::post("add_to_custom_playlist", "Add to Custom Playlist", url)
        .icon(Icon::Play)
        .confirm(
            "Add to Custom Playlist",
            Some(if bulk {
                "Add the selected item(s) to the chosen custom playlist."
            } else {
                "Add the items to the chosen custom playlist."
            }),
            "Add now",
        )
        .field(
            Field::select("playlist", "Custom Playlist", custom_playlists(user).await?)
                .help(&format!(
                    "Select the custom playlist you would like to add the selected {item_label} to."
                ))
                .sets_on_change(None, &[("category", Value::Null), ("mode", json!("select"))]),
        )
        .field(
            Field::select(
                "mode",
                &format!("{group} Selection"),
                modes.iter().map(|(value, label)| ((*value).to_owned(), label.clone())),
            )
            .default("select")
            .hidden_when_all(&no_playlist),
        )
        .field(
            Field::select("category", &format!("Select {group}"), Vec::<(String, String)>::new())
                .placeholder(&format!("Select a {group}"))
                .options_from(categories_url, &["playlist"])
                .visible_when_equals("mode", "select")
                .hidden_when_all(&no_playlist),
        )
        .field(
            Field::text("new_category", &format!("New {group} Name"))
                .visible_when_equals("mode", "create")
                .hidden_when_all(&no_playlist),
        )
        .rules_from::<CustomPlaylistForm>())
}

/// What "Add to Custom Playlist" posts.
#[laravel::input]
#[validate(anyone)]
pub struct CustomPlaylistForm {
    #[serde(default)]
    pub keys: Vec<String>,
    /// Select all's rows instead (`list::Selection`).
    pub selection: Option<crate::http::handlers::ui::resource::list::Selection>,
    #[validate(required, label = "Custom Playlist")]
    playlist: String,
    // Required when sent; a request without it selects
    #[validate(required, one_of(["select", "create", "original"]), label = "Selection")]
    mode: Sometimes<Option<String>>,
    category: Option<String>,
    new_category: Option<String>,
}

/// "Add to Custom Playlist": queues the add of every item in the groups (or categories), once
/// the custom playlist is the user's.
pub async fn add_to_custom_playlist(
    user: &User,
    form: &CustomPlaylistForm,
    ids: Vec<i64>,
    item: Item,
) -> laravel::Result<Redirect> {
    let request = request(user, form, ids, item).await?;
    AddGroupsToCustomPlaylist { request }.dispatch().await?;
    adding()
}

/// "Add to Custom Playlist" for the selected items themselves (`getAddToPlaylistBulkAction()`
/// with `AddToCustomPlaylist`): queues their add, once the custom playlist is the user's.
pub async fn add_items_to_custom_playlist(
    user: &User,
    form: &CustomPlaylistForm,
    ids: Vec<i64>,
    item: Item,
) -> laravel::Result<Redirect> {
    let request = request(user, form, ids, item).await?;
    AddItemsToCustomPlaylist { request }.dispatch().await?;
    adding()
}

/// The add's request, once the custom playlist is the user's and the form is complete.
async fn request(
    user: &User,
    form: &CustomPlaylistForm,
    ids: Vec<i64>,
    item: Item,
) -> laravel::Result<crate::custom_playlist::items::Request> {
    let playlist_id: i64 = form.playlist.parse().map_err(|_| laravel::abort(404))?;
    OutputCustomPlaylist::query()
        .filter(OutputCustomPlaylist::id.eq(playlist_id) & OutputCustomPlaylist::user_id.eq(user.id))
        .first()
        .await?
        .or_abort(404)?;
    let mode = form.mode.present().and_then(|mode| mode.as_deref()).unwrap_or("select");
    let group = if item.series() { "Category" } else { "Group" };
    let filled = |value: &Option<String>| value.as_deref().is_some_and(|value| !value.trim().is_empty());
    if mode == "select" && !filled(&form.category) {
        laravel::validation::invalid!(category => lang::trans(
            "The :attribute field is required.",
            &[("attribute", &lang::get(&format!("Select {group}")))],
        ));
    }
    if mode == "create" && !filled(&form.new_category) {
        laravel::validation::invalid!(new_category => lang::trans(
            "The :attribute field is required.",
            &[("attribute", &lang::get(&format!("New {group} Name")))],
        ));
    }
    // The form's state, as Filament hands `$data` over
    let mut data = json!({ "playlist": playlist_id, "mode": mode });
    if mode == "select" {
        data["category"] = json!(form.category);
    }
    if mode == "create" {
        data["new_category"] = json!(form.new_category);
    }
    Ok(crate::custom_playlist::items::Request {
        user_id: user.id,
        custom_playlist_id: playlist_id,
        ids,
        data,
        r#type: item.r#type().to_owned(),
    })
}

fn adding() -> laravel::Result<Redirect> {
    toast(
        "info",
        "Adding items to custom playlist",
        Some(&lang::get(
            "The selected items are being added to the chosen custom playlist in the background. You will be notified when complete.",
        )),
    )?;
    Ok(Redirect::back())
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct CategoriesQuery {
    playlist: Option<String>,
}

/// The custom playlist's group (or category) tags, by name, for the form's select.
pub async fn categories(user: &User, query: &CategoriesQuery, item: Item) -> laravel::Result<Vec<Choice>> {
    let Some(id) = query.playlist.as_deref().and_then(|id| id.parse::<i64>().ok()) else {
        return Ok(Vec::new());
    };
    let Some(playlist) = OutputCustomPlaylist::query()
        .filter(OutputCustomPlaylist::id.eq(id) & OutputCustomPlaylist::user_id.eq(user.id))
        .first()
        .await?
    else {
        return Ok(Vec::new());
    };
    let tag_type = if item.series() {
        format!("{}-category", playlist.uuid)
    } else {
        playlist.uuid.clone()
    };
    let mut names: Vec<String> = Vec::new();
    for (_, name, _) in crate::custom_playlist::duplicate::tags_of(playlist.id, &tag_type).await? {
        if let Some(name) = name
            && !names.contains(&name)
        {
            names.push(name);
        }
    }
    Ok(names.iter().map(|name| Choice::new(name, name)).collect())
}

/// "Add to Bouquet", posting to `url`.
pub async fn bouquet_action(user: &User, url: impl Into<String>, description: &str) -> laravel::Result<Action> {
    Ok(Action::post("add_to_bouquet", "Add to Bouquet", url)
        .icon(Icon::Layers)
        .confirm("Add to Bouquet", Some(description), "Add now")
        .field(
            Field::select("bouquet", "Bouquet", bouquets::choices(user.id).await?)
                .help("Bouquets are scoped to a single playlist; the selected groups must belong to it. Create bouquets under Playlist Bouquets."),
        )
        .rules_from::<BouquetForm>())
}

/// What "Add to Bouquet" posts.
#[laravel::input]
#[validate(anyone)]
pub struct BouquetForm {
    #[serde(default)]
    pub keys: Vec<String>,
    /// Select all's rows instead (`list::Selection`).
    pub selection: Option<crate::http::handlers::ui::resource::list::Selection>,
    #[validate(required, label = "Bouquet")]
    bouquet: String,
}

/// "Add to Bouquet": the records' stable names join the bouquet (`addGroupRecordsToBouquet()`).
/// `kind` is `live`, `vod` or `category`.
pub async fn add_to_bouquet(
    user: &User,
    form: &BouquetForm,
    kind: &str,
    records: Vec<Named>,
) -> laravel::Result<Redirect> {
    let bouquet: i64 = form.bouquet.parse().map_err(|_| laravel::abort(404))?;
    match bouquets::add(user.id, bouquet, kind, records, fresh_timestamp().await?).await? {
        Added::NotFound => toast("error", "Bouquet not found", None)?,
        Added::Mismatch => toast(
            "danger",
            "Playlist mismatch",
            Some(&lang::get(
                "Bouquets are scoped to a single playlist. Select groups from the bouquet's own playlist only.",
            )),
        )?,
        Added::Malformed => toast(
            "danger",
            "Bouquet not updated",
            Some(&lang::get("The bouquet's group selections could not be read.")),
        )?,
        Added::Added { added, existing } => toast(
            "success",
            "Added to bouquet",
            Some(&lang::trans(
                ":added added, :existing already present.",
                &[("added", &added), ("existing", &existing)],
            )),
        )?,
    }
    Ok(Redirect::back())
}
