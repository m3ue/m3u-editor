//! What the Live Channels, VOD and Series tables add when they list a custom playlist's items
//! (`ChannelsRelationManager`, `VodRelationManager`, `SeriesRelationManager`): the pivot's sort
//! order (and a channel's number) cells, the custom group (or category) column and filter, the
//! default order, and the relation's actions.

use std::collections::HashMap;

use laravel::db::{self, col};

use crate::http::handlers::ui::playlists::custom::items;
use crate::http::handlers::ui::resource::{Action, Choice, Column, Field, Icon, Row, TableFilter, Variant};
use crate::playlist::groups::decimal;
use laravel::lang;

/// Which of the playlist's relations a table lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::http::handlers::ui) enum Members {
    Live,
    Vod,
    Series,
}

impl Members {
    /// The pivot table and its item column.
    fn pivot(self) -> (&'static str, &'static str) {
        match self {
            Self::Live | Self::Vod => ("channel_custom_playlist", "channel_id"),
            Self::Series => ("series_custom_playlist", "series_id"),
        }
    }

    /// The items' table.
    fn table(self) -> &'static str {
        match self {
            Self::Live | Self::Vod => "channels",
            Self::Series => "series",
        }
    }

    /// The items' class in `taggables`.
    fn morph(self) -> &'static str {
        match self {
            Self::Live | Self::Vod => "App\\Models\\Channel",
            Self::Series => "App\\Models\\Series",
        }
    }

    /// The relation's segment of its routes.
    pub(in crate::http::handlers::ui) fn slug(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Vod => "vod",
            Self::Series => "series",
        }
    }

    pub(in crate::http::handlers::ui) fn parse(slug: &str) -> Option<Self> {
        match slug {
            "live" => Some(Self::Live),
            "vod" => Some(Self::Vod),
            "series" => Some(Self::Series),
            _ => None,
        }
    }
}

/// The custom playlist a table lists the items of.
#[derive(Clone, Debug)]
pub(in crate::http::handlers::ui) struct CustomScope {
    pub id: i64,
    pub uuid: String,
    pub members: Members,
}

/// A channel's pivot row.
#[derive(db::FromRow)]
struct ChannelPivot {
    channel_id: i64,
    channel_number: Option<i32>,
    channel_minor: Option<i16>,
    sort: Option<laravel::numeric::Decimal>,
}

/// A series' pivot row.
#[derive(db::FromRow)]
struct SeriesPivot {
    series_id: i64,
    sort: Option<f64>,
}

/// An item's pivot values and custom groups, as the table shows them.
pub(super) struct Membership {
    channel_number: Option<String>,
    sort: Option<String>,
    groups: Vec<String>,
}

/// The Custom Group filter's value for the items in none of the playlist's groups (PHP's
/// Uncategorized tab).
const UNCATEGORIZED: &str = "__uncategorized";

impl CustomScope {
    fn series(&self) -> bool {
        self.members == Members::Series
    }

    /// The relation's routes: `/custom-playlists/{id}/items/live`, `vod` or `series`.
    fn path(&self) -> String {
        format!("/custom-playlists/{}/items/{}", self.id, self.members.slug())
    }

    /// The playlist's groups' tag type (`groupTags()`), or its categories' (`categoryTags()`).
    pub(in crate::http::handlers::ui) fn tag_type(&self) -> String {
        if self.series() {
            format!("{}-category", self.uuid)
        } else {
            self.uuid.clone()
        }
    }

    /// The items' `id` column.
    fn item_id(&self) -> String {
        format!("{}.id", self.members.table())
    }

    /// The pivot row of the outer query's item, selecting `column`.
    fn pivot_value(&self, column: impl Into<db::Selection>) -> db::Builder {
        let (pivot, key) = self.members.pivot();
        db::table(pivot)
            .select([column])
            .filter(col(format!("{pivot}.{key}")).eq(col(self.item_id())))
            .filter(col(format!("{pivot}.custom_playlist_id")).eq(self.id))
    }

    /// The ids of the items carrying one of the playlist's tags of their type.
    fn tagged(&self) -> db::Builder {
        db::table("taggables")
            .join("tags", col("tags.id").eq(col("taggables.tag_id")))
            .select(["taggables.taggable_id"])
            .filter(col("taggables.taggable_type").eq(self.members.morph()))
            .filter(col("tags.type").eq(self.tag_type()))
    }

    /// `$ownerRecord->channels()` (or `series()`): the playlist's items.
    pub(super) fn members<M>(&self, records: db::Builder<M>) -> db::Builder<M> {
        let (pivot, key) = self.members.pivot();
        let attached = db::table(pivot)
            .select([key])
            .filter(col("custom_playlist_id").eq(self.id));
        records.filter(col(self.item_id()).is_in(attached))
    }

    /// `defaultSort()`: the pivot's sort order, else the item's own. Raw, as the builder has no
    /// `COALESCE` over a subquery and a column.
    pub(super) fn ordered<M>(&self, records: db::Builder<M>) -> db::Builder<M> {
        let id = self.id;
        records.order_by(match self.members {
            Members::Live | Members::Vod => db::raw!(
                "COALESCE((SELECT channel_custom_playlist.sort FROM channel_custom_playlist \
                 WHERE channel_custom_playlist.channel_id = channels.id \
                 AND channel_custom_playlist.custom_playlist_id = {id}), channels.sort)"
            )
            .asc(),
            Members::Series => db::raw!(
                "COALESCE((SELECT series_custom_playlist.sort FROM series_custom_playlist \
                 WHERE series_custom_playlist.series_id = series.id \
                 AND series_custom_playlist.custom_playlist_id = {id}), series.sort)"
            )
            .asc(),
        })
    }

    /// The columns sorted by the pivot or the tags (`sortable(query: ...)`), when `column` is
    /// one of them.
    pub(super) fn sorted<M>(&self, records: db::Builder<M>, column: &str, asc: bool) -> Option<db::Builder<M>> {
        let by = |subquery: db::Builder| if asc { subquery.asc() } else { subquery.desc() };
        Some(match column {
            "sort" => records.order_by(by(self.pivot_value(col("sort")))),
            "channel" if !self.series() => {
                let records = records.order_by(by(self.pivot_value(col("channel_number"))));
                if self.members == Members::Vod {
                    records
                } else {
                    records.order_by(by(self.pivot_value(db::raw!("COALESCE(channel_minor, 0)"))))
                }
            }
            // The first of its groups, by id: one row per item
            "custom_group" => records.order_by(by(db::table("taggables")
                .join("tags", col("tags.id").eq(col("taggables.tag_id")))
                .select([col("tags.name->en")])
                .filter(col("taggables.taggable_id").eq(col(self.item_id())))
                .filter(col("taggables.taggable_type").eq(self.members.morph()))
                .filter(col("tags.type").eq(self.tag_type()))
                .order_by(col("tags.id").asc())
                .limit(1))),
            _ => return None,
        })
    }

    /// The custom group column's search (case-insensitive, as PHP's `LOWER() LIKE`).
    pub(super) fn searched(&self, search: &str) -> db::Condition {
        let escaped = search.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        col(self.item_id()).is_in(self.tagged().filter(col("tags.name->en").like(format!("%{escaped}%"))))
    }

    /// The Custom Group filter's query.
    pub(super) fn filtered<M>(&self, records: db::Builder<M>, group: Option<&str>) -> db::Builder<M> {
        match group {
            None | Some("") => records,
            Some(UNCATEGORIZED) => records.filter(col(self.item_id()).is_not_in(self.tagged())),
            Some(name) => {
                records.filter(col(self.item_id()).is_in(self.tagged().filter(col("tags.name->en").eq(name))))
            }
        }
    }

    /// The playlist's group (or category) names, once each.
    async fn tag_names(&self) -> laravel::Result<Vec<String>> {
        let mut names: Vec<String> = Vec::new();
        for (_, name, _) in crate::custom_playlist::duplicate::tags_of(self.id, &self.tag_type()).await? {
            if let Some(name) = name
                && !names.contains(&name)
            {
                names.push(name);
            }
        }
        Ok(names)
    }

    /// The Custom Group (or Category) filter, offering the playlist's and Uncategorized.
    pub(super) async fn filter(&self, value: Option<String>) -> laravel::Result<TableFilter> {
        let mut choices: Vec<Choice> = self
            .tag_names()
            .await?
            .iter()
            .map(|name| Choice::new(name, name))
            .collect();
        choices.push(Choice::new(UNCATEGORIZED, &lang::get!("Uncategorized")));
        let label = if self.series() {
            "Custom Category"
        } else {
            "Custom Group"
        };
        Ok(TableFilter::new("custom_group", label, choices, value))
    }

    /// The page's items' pivot values and custom groups.
    pub(super) async fn memberships(&self, ids: &[i64]) -> laravel::Result<HashMap<i64, Membership>> {
        // Spatie keys a tag's name and slug by the app locale, not the request's
        let locale = laravel::config().app.locale.clone();
        let tags = db::table("taggables")
            .join("tags", col("tags.id").eq(col("taggables.tag_id")))
            .select([
                db::raw!("taggables.taggable_id").alias("taggable_id"),
                db::raw!("tags.name ->> {locale}").alias("name"),
            ])
            .filter(col("taggables.taggable_type").eq(self.members.morph()))
            .filter(col("tags.type").eq(self.tag_type()))
            .filter(col("taggables.taggable_id").is_in(ids))
            .order_by(col("tags.order_column").asc())
            .get::<(i64, Option<String>)>()
            .await?;
        let mut groups: HashMap<i64, Vec<String>> = HashMap::new();
        for (id, name) in tags {
            groups.entry(id).or_default().extend(name);
        }
        let mut memberships = HashMap::new();
        if self.series() {
            let pivots = db::table("series_custom_playlist")
                .select(["series_id", "sort"])
                .filter(col("custom_playlist_id").eq(self.id))
                .filter(col("series_id").is_in(ids))
                .get::<SeriesPivot>()
                .await?;
            for pivot in pivots {
                let membership = Membership {
                    channel_number: None,
                    sort: pivot.sort.map(|sort| sort.to_string()),
                    groups: groups.remove(&pivot.series_id).unwrap_or_default(),
                };
                memberships.insert(pivot.series_id, membership);
            }
            return Ok(memberships);
        }
        let pivots = db::table("channel_custom_playlist")
            .select(["channel_id", "channel_number", "channel_minor", "sort"])
            .filter(col("custom_playlist_id").eq(self.id))
            .filter(col("channel_id").is_in(ids))
            .get::<ChannelPivot>()
            .await?;
        for pivot in pivots {
            // `ChannelNumber::format()`, or a VOD's whole number
            let channel_number = match (pivot.channel_number, pivot.channel_minor) {
                (Some(major), Some(minor)) if self.members == Members::Live => Some(format!("{major}.{minor}")),
                (Some(major), _) => Some(major.to_string()),
                (None, _) => None,
            };
            let membership = Membership {
                channel_number,
                sort: pivot.sort.as_ref().map(|sort| decimal(sort).to_string()),
                groups: groups.remove(&pivot.channel_id).unwrap_or_default(),
            };
            memberships.insert(pivot.channel_id, membership);
        }
        Ok(memberships)
    }

    /// The row's pivot cells over the item's own (`getStateUsing()`), the item's values as their
    /// placeholders, and Detach.
    pub(super) fn row(
        &self,
        mut row: Row,
        membership: Option<&Membership>,
        sort: Option<String>,
        number: Option<String>,
    ) -> Row {
        row.actions.insert(0, "detach".to_owned());
        row = row
            .cell("sort", membership.and_then(|membership| membership.sort.clone()))
            .placeholder("sort", sort.unwrap_or_default())
            .cell(
                "custom_group",
                membership
                    .map(|membership| membership.groups.clone())
                    .unwrap_or_default(),
            );
        if !self.series() {
            row = row
                .cell(
                    "channel",
                    membership.and_then(|membership| membership.channel_number.clone()),
                )
                .placeholder("channel", number.unwrap_or_default());
        }
        row
    }

    /// The columns: the pivot's sort order (and channel number) in place of the item's, and the
    /// custom group (or category) after the group (or category).
    pub(super) fn columns(&self, columns: Vec<Column>) -> Vec<Column> {
        let cells = format!("{}/{{key}}/pivot", self.path());
        let (after, label) = if self.series() {
            ("category", "Playlist Category")
        } else {
            ("group", "Playlist Group")
        };
        let mut scoped = Vec::with_capacity(columns.len() + 1);
        for column in columns {
            match column.name.as_str() {
                "sort" => scoped.push(Column::text_input("sort", "Sort Order", &cells).sortable().toggleable()),
                "channel" if !self.series() => {
                    scoped.push(Column::text_input("channel", "Channel", &cells).sortable().toggleable());
                }
                name if name == after => {
                    scoped.push(column);
                    scoped.push(Column::badge("custom_group", label).sortable().toggleable());
                }
                _ => scoped.push(column),
            }
        }
        scoped
    }

    /// "Create Custom Channel" (live and VOD) and "Attach".
    pub(super) fn header_actions(&self) -> Vec<Action> {
        let mut actions = Vec::new();
        let create = match self.members {
            Members::Live => Some(("Create Custom Channel", "/channels")),
            Members::Vod => Some(("Create Custom VOD", "/vods")),
            Members::Series => None,
        };
        if let Some((label, path)) = create {
            actions.push(
                Action::visit("create", label, format!("{path}/create?custom_playlist={}", self.id))
                    .icon(Icon::Plus)
                    .slide_over(),
            );
        }
        let label = match self.members {
            Members::Live => "Channel",
            Members::Vod => "VOD",
            Members::Series => "Series",
        };
        actions.push(
            Action::post("attach", "Attach", format!("{}/attach", self.path()))
                .variant(Variant::Default)
                .confirm("Attach", None, "Attach")
                .field(Field::search_select(
                    "record_ids",
                    label,
                    format!("{}/attach-options", self.path()),
                    &[],
                    Default::default(),
                ))
                .rules_from::<items::AttachForm>(),
        );
        actions
    }

    /// "Detach", before the item's own row actions.
    pub(super) fn detach_action(&self) -> Action {
        Action::delete("detach", "Detach", format!("{}/{{key}}", self.path()))
            .icon(Icon::CircleX)
            .icon_only()
            .variant(Variant::Destructive)
            .confirm("Detach", Some("Are you sure you would like to do this?"), "Detach")
    }

    /// The item's bulk actions less Add to Custom Playlist and Renumber Channels
    /// (`getTableBulkActions(addToCustom: false, includeRecount: false)`), then the relation's:
    /// Renumber Channels and Sort Alpha inside this playlist (channels only), Add to custom group
    /// (or category) and Detach Selected.
    pub(super) async fn bulk_actions(&self, own: Vec<Action>) -> laravel::Result<Vec<Action>> {
        let mut actions: Vec<Action> = own
            .into_iter()
            .map(|mut action| {
                action
                    .children
                    .retain(|child| child.name != "add_to_custom_playlist" && child.name != "recount");
                action
            })
            .collect();
        let path = self.path();
        let tags: Vec<(String, String)> = self
            .tag_names()
            .await?
            .into_iter()
            .map(|name| (name.clone(), name))
            .collect();
        let options = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()))
                .collect()
        };
        let mut relation = Vec::new();
        if !self.series() {
            relation.extend([
                Action::post("recount_custom", "Renumber Channels", format!("{path}/recount"))
                    .icon(Icon::Hash)
                    .confirm(
                        "Renumber Channels",
                        Some("Renumber the selected channels only inside this custom playlist. The original channel numbers will not change."),
                        "Renumber now",
                    )
                    .field(Field::number("start", "Start Number", None, None).default("1"))
                    .rules_from::<items::RecountForm>(),
                Action::post("sort_alpha_custom", "Sort Alpha", format!("{path}/sort"))
                    .icon(Icon::ArrowDownAZ)
                    .confirm(
                        "Sort Alpha",
                        Some("Sort the selected channels alphabetically? This will update their sort order within this custom playlist."),
                        "Sort now",
                    )
                    .field(
                        Field::select(
                            "column",
                            "Sort By",
                            options(&[
                                ("title", "Title (or override if set)"),
                                ("name", "Name (or override if set)"),
                                ("stream_id", "ID (or override if set)"),
                                ("channel", "Channel No."),
                            ]),
                        )
                        .default("title"),
                    )
                    .field(
                        Field::select(
                            "sort",
                            "Sort Order",
                            options(&[("ASC", "A to Z or 0 to 9"), ("DESC", "Z to A or 9 to 0")]),
                        )
                        .default("ASC"),
                    )
                    .rules_from::<items::SortForm>(),
            ]);
        }
        let (add, add_label, select_label, add_description, add_submit, detach_description) = if self.series() {
            (
                "add_to_category",
                "Add to custom category",
                "Select category",
                "Add to category",
                "Yes, add to category",
                "Detach selected series from custom playlist",
            )
        } else {
            (
                "add_to_group",
                "Add to custom group",
                "Select group",
                "Add to group",
                "Yes, add to group",
                if self.members == Members::Vod {
                    "Detach selected VOD from custom playlist"
                } else {
                    "Detach selected channels from custom playlist"
                },
            )
        };
        relation.extend([
            Action::post(add, add_label, format!("{path}/group"))
                .icon(Icon::SquarePlus)
                .confirm(add_label, Some(add_description), add_submit)
                .field(Field::select("group", select_label, tags))
                .rules_from::<items::GroupForm>(),
            Action::delete("detach", "Detach Selected", path.clone()).confirm(
                "Detach Selected",
                Some(detach_description),
                "Detach Selected",
            ),
        ]);
        actions.push(Action::group("custom_playlist", "Custom Playlist", relation));
        Ok(actions)
    }
}
