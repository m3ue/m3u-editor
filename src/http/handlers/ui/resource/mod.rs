//! The UI's resource kit, in place of Filament's tables and actions: a page describes its table
//! (columns, rows, search, sort, pages) and its actions (header, row and bulk, each with an
//! optional confirmation and form) here, and `resources/js/components/resource` draws them.
//! Every action posts to a route of the page's own, which does the work and redirects back
//! with a [`toast`]. `m3ue-worker make:resource` writes a new page on this kit.

pub mod asset_picker;
pub mod cron_helper;
pub mod list;
pub mod regex_tester;
pub mod rules;

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

use laravel::db::{self, col};
use laravel::inertia;
use laravel::prelude::Router;
use laravel::validation::{Rule, Validate};
use laravel_rust_wayfinder::typescript;
use serde::Serialize;
use serde_json::Value;

/// How many rows a page shows unless the table says otherwise.
pub const PER_PAGE: usize = 25;

/// A table, as the page's props carry it.
#[typescript]
#[derive(Clone, Debug, Default, Serialize)]
pub struct Table {
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
    /// The search box's text, when the table has one.
    pub search: Option<String>,
    pub searchable: bool,
    pub sort: Option<Sort>,
    pub pagination: Pagination,
    /// The actions above the table.
    pub header_actions: Vec<Action>,
    /// The actions on each row (those its `actions` name).
    pub row_actions: Vec<Action>,
    /// The actions on the selected rows. The table has checkboxes when there are any.
    pub bulk_actions: Vec<Action>,
    /// What the table says when it has no rows.
    pub empty: String,
    /// The row action a click on the row runs (Filament's `recordAction()`). Unset, it's the
    /// row's `edit` action, else its `view`.
    pub record_action: Option<String>,
    /// Reload the rows every this many seconds (Filament's `poll()`), while the page is open.
    pub poll: Option<u32>,
    /// Selects above the rows that narrow them, each sent as `?{name}=value`.
    pub filters: Vec<TableFilter>,
    /// Tabs above the rows that narrow them (Filament's list tabs, `getTabs()`), the picked one
    /// sent as `?activeTab=`.
    pub tabs: Vec<TableTab>,
    /// The picked tab.
    pub active_tab: Option<String>,
    /// The table offers Select all (Filament's select all across pages): every row of its query,
    /// not just the page's. Its bulk actions then take a `list::Selection` carrying this scope
    /// (which rows the table lists: a group's, a playlist's), the table's tab, search and
    /// filters, and the rows unticked since, which the handler resolves through the same query.
    pub select_all: Option<Value>,
}

impl Table {
    /// Offers Select all, its bulk actions resolving `scope` (`select_all`).
    pub fn select_all(mut self, scope: Value) -> Self {
        self.select_all = Some(scope);
        self
    }

    /// Every row offers all of the table's row actions (each of a menu's too), for a list whose
    /// rows don't differ in what they offer.
    pub fn offer_every_row_action(mut self) -> Self {
        let names: Vec<String> = self
            .row_actions
            .iter()
            .flat_map(|action| std::iter::once(action).chain(action.children.iter()))
            .map(|action| action.name.clone())
            .collect();
        for row in &mut self.rows {
            row.actions = names.clone();
        }
        self
    }
}

/// One of a table's tabs, with how many rows it holds.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct TableTab {
    pub name: String,
    pub label: String,
    pub icon: Option<Icon>,
    pub badge: Option<i64>,
}

impl TableTab {
    pub fn new(name: &str, label: &str, icon: Option<Icon>, badge: Option<i64>) -> Self {
        Self {
            name: name.to_owned(),
            label: label.to_owned(),
            icon,
            badge,
        }
    }
}

/// A filter of a table's rows (Filament's `SelectFilter` and `TernaryFilter`): one of its
/// options, or all rows while none is picked; or a date (a `Filter` of a `DatePicker`). The
/// page's query reads it back.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct TableFilter {
    pub name: String,
    pub label: String,
    pub kind: FilterKind,
    pub options: Vec<Choice>,
    /// The picked option, or the date as `Y-m-d`.
    pub value: Option<String>,
}

/// How a filter picks its value.
#[typescript]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterKind {
    Select,
    Date,
}

impl TableFilter {
    pub fn new(name: &str, label: &str, options: Vec<Choice>, value: Option<String>) -> Self {
        // Only a value it offers
        let value = value.filter(|value| options.iter().any(|option| &option.value == value));
        Self {
            name: name.to_owned(),
            label: label.to_owned(),
            kind: FilterKind::Select,
            options,
            value,
        }
    }

    /// A date picked on a calendar, as `Y-m-d` (anything else is ignored).
    pub fn date(name: &str, label: &str, value: Option<String>) -> Self {
        let value = value.filter(|value| value.parse::<laravel::time::civil::Date>().is_ok());
        Self {
            name: name.to_owned(),
            label: label.to_owned(),
            kind: FilterKind::Date,
            options: Vec::new(),
            value,
        }
    }

    /// The picked date.
    pub fn date_value(&self) -> Option<laravel::time::civil::Date> {
        self.value.as_deref().and_then(|value| value.parse().ok())
    }
}

/// A column.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct Column {
    /// The row's cell it shows.
    pub name: String,
    pub label: String,
    pub kind: ColumnKind,
    pub sortable: bool,
    /// The user may hide it (Filament's `toggleable()`).
    pub toggleable: bool,
    /// Hidden until the user shows it (`toggleable(isToggledHiddenByDefault: true)`).
    pub hidden: bool,
    /// What the header's tooltip says.
    pub tooltip: Option<String>,
    /// A badge's color for each value (Filament's `color()`); others are gray.
    pub colors: BTreeMap<String, Tone>,
    /// Where a toggle cell sends its new value (`{key}` is the row's key), as `{name: bool}`.
    pub url: Option<String>,
    /// A select cell's options.
    pub options: Vec<Choice>,
    /// An icon cell's icon and color for each of its values (Filament's `IconColumn` with
    /// `icon()` and `color()`).
    pub icons: BTreeMap<String, StateIcon>,
    /// An image cell's height in pixels (Filament's `ImageColumn::height()`), else 40.
    pub image_height: Option<u16>,
}

/// An icon cell's look for one value.
#[typescript]
#[derive(Clone, Copy, Debug, Serialize)]
pub struct StateIcon {
    pub icon: Icon,
    pub tone: Tone,
}

/// A badge's color.
#[typescript]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    Gray,
    /// The app's brand color (Filament's `primary`).
    Primary,
    Info,
    Success,
    Warning,
    Danger,
}

/// How a column's cells look.
#[typescript]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnKind {
    Text,
    /// Muted, monospaced text, for paths and ids.
    Code,
    /// A badge, or one per item of a list.
    Badge,
    /// A check or a cross.
    Boolean,
    /// A bar for a percentage (0 to 100).
    Progress,
    /// A switch that saves on change (Filament's `ToggleColumn`), to the column's `url`.
    Toggle,
    /// An image from the cell's URL (Filament's `ImageColumn`).
    Image,
    /// A text box that saves on blur or Enter (Filament's `TextInputColumn`), to the column's
    /// `url`; an emptied one saves null. The row's `placeholder` shows in it while it's empty.
    TextInput,
    /// A select that saves on change (Filament's `SelectColumn`), to the column's `url`; its
    /// placeholder clears it back to null.
    Select,
    /// An icon for the cell's value, from the column's `icons`.
    Icon,
    /// The cell's text linking to the row's `url` of the column's name, in a new tab, or the
    /// row's placeholder while empty (Filament's `url()->openUrlInNewTab()` and `placeholder()`).
    Link,
}

impl Column {
    pub fn new(name: &str, label: &str, kind: ColumnKind) -> Self {
        Self {
            name: name.to_owned(),
            label: label.to_owned(),
            kind,
            sortable: false,
            toggleable: false,
            hidden: false,
            tooltip: None,
            colors: BTreeMap::new(),
            url: None,
            options: Vec::new(),
            icons: BTreeMap::new(),
            image_height: None,
        }
    }

    /// An icon for each value the cells hold.
    pub fn icon(name: &str, label: &str, states: &[(&str, Icon, Tone)]) -> Self {
        let mut column = Self::new(name, label, ColumnKind::Icon);
        column.icons = states
            .iter()
            .map(|(value, icon, tone)| {
                (
                    (*value).to_owned(),
                    StateIcon {
                        icon: *icon,
                        tone: *tone,
                    },
                )
            })
            .collect();
        column
    }

    pub fn progress(name: &str, label: &str) -> Self {
        Self::new(name, label, ColumnKind::Progress)
    }

    /// A switch saving to `url` (with `{key}`).
    pub fn toggle(name: &str, label: &str, url: impl Into<String>) -> Self {
        let mut column = Self::new(name, label, ColumnKind::Toggle);
        column.url = Some(url.into());
        column
    }

    pub fn image(name: &str, label: &str) -> Self {
        Self::new(name, label, ColumnKind::Image)
    }

    /// A link to each row's `url()` of this name.
    pub fn link(name: &str, label: &str) -> Self {
        Self::new(name, label, ColumnKind::Link)
    }

    /// A select of `options` saving to `url` (with `{key}`).
    pub fn select(name: &str, label: &str, url: impl Into<String>, options: Vec<Choice>) -> Self {
        let mut column = Self::new(name, label, ColumnKind::Select);
        column.url = Some(url.into());
        column.options = options;
        column
    }

    /// A text box saving to `url` (with `{key}`).
    pub fn text_input(name: &str, label: &str, url: impl Into<String>) -> Self {
        let mut column = Self::new(name, label, ColumnKind::TextInput);
        column.url = Some(url.into());
        column
    }

    /// An image cell's height in pixels (Filament's `ImageColumn::height()`).
    pub fn image_height(mut self, pixels: u16) -> Self {
        self.image_height = Some(pixels);
        self
    }

    pub fn toggleable(mut self) -> Self {
        self.toggleable = true;
        self
    }

    /// Hidden until the user shows it.
    pub fn hidden(mut self) -> Self {
        self.toggleable = true;
        self.hidden = true;
        self
    }

    pub fn tooltip(mut self, tooltip: &str) -> Self {
        self.tooltip = Some(tooltip.to_owned());
        self
    }

    /// A badge's color for each of its values (`*` for any other value).
    pub fn colors(mut self, colors: &[(&str, Tone)]) -> Self {
        self.colors = colors
            .iter()
            .map(|(value, tone)| ((*value).to_owned(), *tone))
            .collect();
        self
    }

    pub fn text(name: &str, label: &str) -> Self {
        Self::new(name, label, ColumnKind::Text)
    }

    pub fn code(name: &str, label: &str) -> Self {
        Self::new(name, label, ColumnKind::Code)
    }

    pub fn badge(name: &str, label: &str) -> Self {
        Self::new(name, label, ColumnKind::Badge)
    }

    pub fn boolean(name: &str, label: &str) -> Self {
        Self::new(name, label, ColumnKind::Boolean)
    }

    pub fn sortable(mut self) -> Self {
        self.sortable = true;
        self
    }
}

/// A row: its key (what row and bulk actions receive), its cells, already formatted, the row
/// actions it offers, and what their forms start with (an edit form's current values).
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct Row {
    pub key: String,
    pub cells: BTreeMap<String, Value>,
    pub actions: Vec<String>,
    pub values: BTreeMap<String, Value>,
    /// A cell's second, muted line (Filament's `description()`).
    pub descriptions: BTreeMap<String, String>,
    /// A text input cell's placeholder (and tooltip), or what an empty link cell says.
    pub placeholders: BTreeMap<String, String>,
    /// A cell's own tooltip (Filament's `tooltip()` over the record).
    pub tooltips: BTreeMap<String, String>,
    /// Row actions shown but not usable, and toggle cells that can't change.
    pub disabled: Vec<String>,
    /// Where a row action goes for this row, over the action's `url`, and where a link cell
    /// of the name points.
    pub urls: BTreeMap<String, String>,
    /// The row has a checkbox for bulk actions (`checkIfRecordIsSelectableUsing()`).
    pub selectable: bool,
    /// The row can be dragged to a new place while the table sorts (Filament's reorder query
    /// leaving it out, as a group the next sync renumbers).
    pub sortable: bool,
    /// Row actions drawn differently for this row (its own confirmation text or a field's own
    /// options, as Filament's closures over the record give), by name.
    pub overrides: BTreeMap<String, Action>,
}

impl Row {
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            cells: BTreeMap::new(),
            actions: Vec::new(),
            values: BTreeMap::new(),
            descriptions: BTreeMap::new(),
            placeholders: BTreeMap::new(),
            tooltips: BTreeMap::new(),
            disabled: Vec::new(),
            urls: BTreeMap::new(),
            selectable: true,
            sortable: true,
            overrides: BTreeMap::new(),
        }
    }

    /// The table's row action of the same name, drawn as `action` for this row.
    pub fn action(mut self, action: Action) -> Self {
        self.overrides.insert(action.name.clone(), action);
        self
    }

    /// A cell's second line.
    /// A text input cell's placeholder, shown while it's empty.
    pub fn placeholder(mut self, name: &str, placeholder: impl Into<String>) -> Self {
        self.placeholders.insert(name.to_owned(), placeholder.into());
        self
    }

    /// A cell's tooltip.
    pub fn tooltip(mut self, name: &str, tooltip: impl Into<String>) -> Self {
        self.tooltips.insert(name.to_owned(), tooltip.into());
        self
    }

    pub fn description(mut self, name: &str, description: impl Into<String>) -> Self {
        self.descriptions.insert(name.to_owned(), description.into());
        self
    }

    /// Shows a row action, or a toggle cell, as disabled.
    pub fn disable(mut self, name: &str) -> Self {
        self.disabled.push(name.to_owned());
        self
    }

    /// Where the named row action goes for this row.
    pub fn url(mut self, action: &str, url: impl Into<String>) -> Self {
        self.urls.insert(action.to_owned(), url.into());
        self
    }

    /// No checkbox: bulk actions can't take the row.
    pub fn unselectable(mut self) -> Self {
        self.selectable = false;
        self
    }

    /// No drag handle: a drag reorder can't move the row.
    pub fn unsortable(mut self) -> Self {
        self.sortable = false;
        self
    }

    pub fn cell(mut self, name: &str, value: impl Into<Value>) -> Self {
        self.cells.insert(name.to_owned(), value.into());
        self
    }

    /// The value a row action's field starts with, over the field's default.
    pub fn value(mut self, name: &str, value: impl Into<Value>) -> Self {
        self.values.insert(name.to_owned(), value.into());
        self
    }

    /// The row actions this row offers, by name.
    pub fn actions(mut self, names: &[&str]) -> Self {
        self.actions = names.iter().map(|name| (*name).to_owned()).collect();
        self
    }
}

/// The table's order.
#[typescript]
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Sort {
    pub column: String,
    pub direction: Direction,
}

#[typescript]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, serde::Deserialize, laravel::Enum)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    #[default]
    Asc,
    Desc,
}

/// Which page of rows the table shows.
#[typescript]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Pagination {
    pub page: usize,
    pub per_page: usize,
    pub total: usize,
    pub last_page: usize,
}

/// A table's query string: `?search=..&sort=..&direction=..&page=..`, as the table sends it.
#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct TableQuery {
    pub search: Option<String>,
    pub sort: Option<String>,
    pub direction: Option<Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    pub page: usize,
}

impl TableQuery {
    /// The order asked for, when `sortable` allows it.
    pub fn sort(&self, sortable: &[&str]) -> Option<Sort> {
        let column = self.sort.as_deref().filter(|column| sortable.contains(column))?;
        Some(Sort {
            column: column.to_owned(),
            direction: self.direction.unwrap_or_default(),
        })
    }

    /// The search text, trimmed, when there is any.
    pub fn search(&self) -> Option<&str> {
        self.search
            .as_deref()
            .map(str::trim)
            .filter(|search| !search.is_empty())
    }
}

/// A table over rows held in memory (a disk listing, say): searched case-insensitively over
/// `searchable`'s text, sorted by the query's column (by `sort_key`, else naturally on the
/// cell's text), then paged.
pub struct Listing<T> {
    pub items: Vec<T>,
    pub searchable: fn(&T) -> String,
    pub sort_key: fn(&T, &str) -> Option<SortKey>,
}

/// A value rows are ordered by.
#[derive(Clone, Debug, PartialEq, PartialOrd)]
pub enum SortKey {
    Number(f64),
    Text(String),
}

impl<T> Listing<T> {
    /// The rows of the query's page, with what the table needs to page and sort them.
    pub fn query(mut self, query: &TableQuery, sortable: &[&str]) -> (Vec<T>, Option<Sort>, Pagination) {
        if let Some(search) = query.search().map(str::to_lowercase) {
            let searchable = self.searchable;
            self.items
                .retain(|item| searchable(item).to_lowercase().contains(&search));
        }
        let sort = query.sort(sortable);
        if let Some(sort) = &sort {
            let key = self.sort_key;
            self.items.sort_by(|a, b| {
                let order = compare(key(a, &sort.column), key(b, &sort.column));
                if sort.direction == Direction::Desc {
                    order.reverse()
                } else {
                    order
                }
            });
        }
        let total = self.items.len();
        let last_page = total.div_ceil(PER_PAGE).max(1);
        let page = query.page.clamp(1, last_page);
        let items = self
            .items
            .into_iter()
            .skip((page - 1) * PER_PAGE)
            .take(PER_PAGE)
            .collect();
        let pagination = Pagination {
            page,
            per_page: PER_PAGE,
            total,
            last_page,
        };
        (items, sort, pagination)
    }
}

/// A table over a model query, paged in the database: searched with `ilike` over `searchable`'s
/// columns, ordered by the query's column when `sortable` allows it (else the query's own order),
/// then by `key` so rows keep their pages. Column names only ever come from these allowlists.
pub async fn paginate<M>(
    builder: db::Builder<M>,
    query: &TableQuery,
    searchable: &[&str],
    sortable: &[&str],
    key: &str,
) -> laravel::Result<(Vec<M>, Option<Sort>, Pagination)>
where
    M: laravel::model::Model + Send + 'static,
{
    let mut builder = builder;
    if let Some(search) = query.search().filter(|_| !searchable.is_empty()) {
        let terms: Vec<db::Condition> = searchable.iter().map(|column| col(*column).contains(search)).collect();
        builder = builder.filter(db::any(terms));
    }
    let sort = query.sort(sortable);
    if let Some(sort) = &sort {
        let column = col(sort.column.as_str());
        builder = builder.unordered().order_by(match sort.direction {
            Direction::Asc => column.asc(),
            Direction::Desc => column.desc(),
        });
    }
    let paginator = builder
        .order_by(col(key))
        .paginate(PER_PAGE as u64)
        .page(Some(query.page as u64))
        .await?;
    let pagination = Pagination {
        page: paginator.current_page() as usize,
        per_page: paginator.per_page() as usize,
        total: paginator.total() as usize,
        last_page: (paginator.last_page() as usize).max(1),
    };
    Ok((paginator.into_items(), sort, pagination))
}

fn compare(a: Option<SortKey>, b: Option<SortKey>) -> Ordering {
    match (a, b) {
        (Some(SortKey::Text(a)), Some(SortKey::Text(b))) => natural(&a, &b),
        (a, b) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
    }
}

/// `SORT_NATURAL`: digit runs compare as numbers.
pub fn natural(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let take = |chars: &mut std::iter::Peekable<std::str::Chars<'_>>| {
                    let mut digits = String::new();
                    while let Some(digit) = chars.next_if(char::is_ascii_digit) {
                        digits.push(digit);
                    }
                    digits
                };
                let (x, y) = (take(&mut a), take(&mut b));
                let (x, y) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
                match x.len().cmp(&y.len()).then_with(|| x.cmp(y)) {
                    Ordering::Equal => {}
                    order => return order,
                }
            }
            (Some(x), Some(y)) => {
                if x != y {
                    return x.cmp(&y);
                }
                a.next();
                b.next();
            }
        }
    }
}

/// An action: a button, which may ask for confirmation and fill a form before it posts
/// (or, for a link, before it opens).
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct Action {
    pub name: String,
    pub label: String,
    pub icon: Option<Icon>,
    pub variant: Variant,
    /// Only the icon shows, with the label as its tooltip.
    pub icon_only: bool,
    /// Where it goes. A row action's `{key}` is the row's key; a bulk action posts the keys.
    pub url: String,
    pub method: Method,
    /// A link (a download) instead of a submission.
    pub link: bool,
    pub confirm: Option<Confirm>,
    pub fields: Vec<Field>,
    /// A menu of these actions instead of a button of its own. A row shows those it offers.
    pub children: Vec<Action>,
    /// A group opens a dialog of its actions, in sections, instead of a menu (Filament's
    /// `ModalActionGroup`, for a menu too long to drop down).
    pub modal: bool,
    /// The heading of the section it sits under in a `modal()` group's dialog.
    pub section: Option<String>,
    /// Shown but not usable (a page header's own; a row's are `Row::disable`).
    pub disabled: bool,
    /// A dialog to read, closed rather than submitted (Filament's `modalSubmitAction(false)`).
    pub view_only: bool,
    /// Opens its URL's stream (a `crate::player::PlayerItem`) in the floating player.
    pub play: bool,
    /// A page of the app (a record's edit or view page) drawn in a sheet over the page it's run
    /// from, instead of opened in its place (Filament's `slideOver()`).
    pub slide_over: bool,
}

/// What an action's dialog says.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct Confirm {
    pub title: String,
    pub description: Option<String>,
    pub submit_label: String,
}

#[typescript]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Variant {
    Default,
    Secondary,
    Outline,
    Ghost,
    Destructive,
}

#[typescript]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

/// The icons actions may show (Lucide's, in `components/resource/icons.ts`). Add one in both
/// places.
#[typescript]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Icon {
    ArchiveRestore,
    ArrowDownAZ,
    ArrowLeft,
    ArrowLeftRight,
    ArrowUpRight,
    Ban,
    Bookmark,
    BellRing,
    CalendarClock,
    CalendarDays,
    Check,
    CircleCheck,
    CircleHelp,
    CircleMinus,
    CircleStop,
    CircleX,
    ClipboardCopy,
    Clock,
    Copy,
    Cpu,
    Database,
    DatabaseBackup,
    Download,
    Ellipsis,
    Eraser,
    ExternalLink,
    Eye,
    EyeOff,
    FileDown,
    FileText,
    Film,
    Fingerprint,
    Funnel,
    Globe,
    Hand,
    IdCard,
    Image,
    HardDrive,
    Hash,
    History,
    KeyRound,
    Layers,
    Languages,
    LayoutGrid,
    Link,
    List,
    LockOpen,
    Mail,
    MessageSquare,
    Minus,
    Pencil,
    Play,
    Plus,
    QrCode,
    RefreshCw,
    Repeat,
    Rocket,
    RotateCcw,
    Scissors,
    ScrollText,
    Search,
    Send,
    Server,
    Settings,
    ShieldAlert,
    ShieldCheck,
    Shrink,
    Signal,
    Smartphone,
    Sparkles,
    SquarePlus,
    Star,
    Tag,
    Trash2,
    TriangleAlert,
    Trophy,
    Tv,
    Undo2,
    Unlink,
    Upload,
    User,
    UserPlus,
    VenetianMask,
    Video,
    Wifi,
    X,
    Zap,
}

impl Action {
    fn new(name: &str, label: &str, url: impl Into<String>, method: Method) -> Self {
        Self {
            name: name.to_owned(),
            label: label.to_owned(),
            icon: None,
            variant: Variant::Outline,
            icon_only: false,
            url: url.into(),
            method,
            link: false,
            confirm: None,
            fields: Vec::new(),
            children: Vec::new(),
            modal: false,
            section: None,
            disabled: false,
            view_only: false,
            play: false,
            slide_over: false,
        }
    }

    /// Plays a stream in the floating player: its URL answers the `crate::player::PlayerItem`
    /// (`/player/items/{kind}/{key}`), as the panel's Play actions dispatched
    /// `openFloatingStream`.
    pub fn play(name: &str, label: &str, url: impl Into<String>) -> Self {
        let mut action = Self::new(name, label, url, Method::Get).icon(Icon::Play).icon_only();
        action.play = true;
        action
    }

    /// A dialog that only shows its fields, with a Close button and nothing to submit.
    pub fn view_only(mut self) -> Self {
        self.view_only = true;
        self
    }

    /// Draws a `visit()`'s page in a sheet over the current page (Filament's `slideOver()`):
    /// its form, saved back to the page underneath, or the details `RecordSheet` knows. A
    /// modified click still opens the page itself.
    pub fn slide_over(mut self) -> Self {
        self.slide_over = true;
        self
    }

    /// A page of the app, opened in place.
    pub fn visit(name: &str, label: &str, url: impl Into<String>) -> Self {
        Self::new(name, label, url, Method::Get)
    }

    /// A menu of actions.
    pub fn group(name: &str, label: &str, actions: Vec<Action>) -> Self {
        let mut group = Self::new(name, label, String::new(), Method::Get);
        group.children = actions;
        group
    }

    /// A group's actions in a dialog, under their `section()` headings, instead of a menu.
    pub fn modal(mut self) -> Self {
        self.modal = true;
        self
    }

    /// Puts each action under a heading in a `modal()` group's dialog.
    pub fn section(heading: &str, actions: Vec<Action>) -> Vec<Action> {
        actions
            .into_iter()
            .map(|mut action| {
                action.section = Some(heading.to_owned());
                action
            })
            .collect()
    }

    pub fn post(name: &str, label: &str, url: impl Into<String>) -> Self {
        Self::new(name, label, url, Method::Post)
    }

    pub fn put(name: &str, label: &str, url: impl Into<String>) -> Self {
        Self::new(name, label, url, Method::Put)
    }

    /// A deletion, confirmed first.
    pub fn delete(name: &str, label: &str, url: impl Into<String>) -> Self {
        Self::new(name, label, url, Method::Delete)
            .icon(Icon::Trash2)
            .variant(Variant::Destructive)
    }

    /// A link, opened in a new tab (a download).
    pub fn link(name: &str, label: &str, url: impl Into<String>) -> Self {
        let mut action = Self::new(name, label, url, Method::Get);
        action.link = true;
        action
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn variant(mut self, variant: Variant) -> Self {
        self.variant = variant;
        self
    }

    pub fn icon_only(mut self) -> Self {
        self.icon_only = true;
        self
    }

    pub fn confirm(mut self, title: &str, description: Option<&str>, submit_label: &str) -> Self {
        self.confirm = Some(Confirm {
            title: title.to_owned(),
            description: description.map(str::to_owned),
            submit_label: submit_label.to_owned(),
        });
        self
    }

    /// Several fields, in order.
    pub fn with_fields(self, fields: Vec<Field>) -> Self {
        fields.into_iter().fold(self, Self::field)
    }

    pub fn field(mut self, field: Field) -> Self {
        self.fields.push(field);
        self
    }

    /// Marks its dialog's fields required as `T`, the input its route validates, declares them
    /// (see `Form::rules_from`).
    #[must_use]
    pub fn rules_from<T: Validate>(mut self) -> Self {
        apply_declared::<T>(&mut self.fields);
        self
    }

    /// A row action for one record, for a page header: `{key}` filled in, a menu keeping only
    /// the actions `offered` names, and those `disabled` names shown but not usable.
    pub fn for_record(mut self, key: &str, offered: &[&str], disabled: &[&str]) -> Self {
        self.url = self.url.replace("{key}", key);
        self.disabled = disabled.contains(&self.name.as_str());
        self.children = std::mem::take(&mut self.children)
            .into_iter()
            .filter(|child| offered.contains(&child.name.as_str()))
            .map(|child| child.for_record(key, offered, disabled))
            .collect();
        self
    }
}

/// A form field, in an action's dialog or a form page.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct Field {
    pub name: String,
    pub label: String,
    pub help: Option<String>,
    pub required: bool,
    /// The conditional presence rules its input type declares (`required_if`,
    /// `required_without`, ...), which the form evaluates to mark it required while they hold.
    pub presence: Vec<Presence>,
    pub input: Input,
    /// The values other fields must hold for this one to show: hidden (and not sent) while
    /// any doesn't.
    pub visible_when: Vec<Condition>,
    /// Values that, all held at once, hide it (for Filament's `visible(! a || ! b)`).
    pub hidden_when: Vec<Condition>,
    /// Shown but not editable (Filament's `disabled()`).
    pub disabled: bool,
    /// A warning beside the label (Filament's `hintIcon()` tooltip).
    pub hint: Option<String>,
    /// An explanation beside the label (a question-mark `hintIcon()` tooltip).
    pub info: Option<String>,
    /// Plain text beside the label (Filament's text `hint()`, as the M3U attribute a field fills).
    pub note: Option<String>,
    /// Labels it takes while another field holds a value (Filament's `label(fn (Get $get))`),
    /// the first that holds winning.
    pub label_variants: Vec<LabelVariant>,
    /// Placeholders it takes the same way.
    pub placeholder_variants: Vec<LabelVariant>,
    /// Help texts it takes the same way (Filament's `helperText(fn (Get $get))`).
    pub help_variants: Vec<LabelVariant>,
    /// Values that, all held at once, keep it from changing (Filament's `disabled(fn (Get $get))`).
    pub disabled_when: Vec<Condition>,
    /// A link beside the label (a "Learn More" `hintAction()` with a `url()`).
    pub link: Option<FieldLink>,
    /// A select's options while another field holds a value (Filament's `options(fn (Get $get))`),
    /// the first that holds winning.
    pub option_variants: Vec<OptionsVariant>,
    /// Values it sets on other fields (of its own repeater item, in a repeater) when it
    /// changes (Filament's `afterStateUpdated()` with `$set`), applied in order.
    pub effects: Vec<Effect>,
    /// Where a select's options come from instead (Filament's `options(fn (Get $get))` with a
    /// lookup): fetched again whenever a field it follows changes.
    pub options_from: Option<OptionsSource>,
    /// Text after the input (Filament's `suffix()`).
    pub suffix: Option<String>,
    pub placeholder: Option<String>,
    /// How many of its section's columns it takes (Filament's `columnSpan()`).
    pub column_span: ColumnSpan,
    /// Buttons beside the input (Filament's `suffixAction()`).
    pub actions: Vec<FieldAction>,
    /// The regex tester beside it (`RegexTesterAction`).
    pub regex_tester: Option<RegexTester>,
    /// A button beside a text input that copies its value (the `copy-to-clipboard` hint).
    pub copyable: bool,
    /// Upload and Browse Library buttons beside a media URL input (`AssetPickerAction`), which
    /// fill it with an image's URL from the asset library.
    pub asset_picker: Option<AssetPicker>,
    /// A "Create" button beside a select's or multi-select's label (Filament's
    /// `createOptionForm()`): a multi-select adds the new option to its picks, a select picks it.
    pub create_option: Option<CreateOption>,
    /// The fieldset it's drawn in (`FormSection::fieldset`), with the fields beside it that name
    /// the same one.
    pub fieldset: Option<FieldsetHead>,
}

/// A media URL field's Upload and Browse Library buttons (`Field::asset_picker`), which use
/// `/asset-picker`.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct AssetPicker {
    /// The image types the upload's file picker takes.
    pub accept: Vec<String>,
}

/// A dialog that makes a new option for a select (Filament's `createOptionForm()` and
/// `createOptionUsing()`): its `fields`, with the form's `sends` fields, are posted as JSON to
/// `url`, which answers with a `CreatedOption`, and the select picks the new option.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct CreateOption {
    pub url: String,
    pub title: String,
    pub sends: Vec<String>,
    pub fields: Vec<Field>,
}

/// What a `CreateOption`'s route answers: the new option, and the toast that says so.
#[derive(Clone, Debug, Serialize)]
pub struct CreatedOption {
    pub option: Choice,
    pub title: String,
    pub description: Option<String>,
}

impl CreateOption {
    pub fn new(title: &str, url: impl Into<String>, fields: Vec<Field>) -> Self {
        Self {
            url: url.into(),
            title: title.to_owned(),
            sends: Vec::new(),
            fields,
        }
    }

    /// The form's fields it sends with its own.
    pub fn sends(mut self, fields: &[&str]) -> Self {
        self.sends = fields.iter().map(|field| (*field).to_owned()).collect();
        self
    }

    /// Marks its fields required as `T`, the input its route validates, declares them.
    #[must_use]
    pub fn rules_from<T: Validate>(mut self) -> Self {
        apply_declared::<T>(&mut self.fields);
        self
    }
}

/// A stats widget's card (Filament's `StatsOverviewWidget\Stat`): its value, with a line of
/// description and an icon below it.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct Stat {
    pub label: String,
    pub value: String,
    pub description: String,
    pub icon: Icon,
}

/// A summary's chip: a short value with an icon (a duration, a rating).
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct SummaryChip {
    pub label: String,
    pub icon: Option<Icon>,
    pub tone: Option<Tone>,
}

impl SummaryChip {
    pub fn new(label: impl Into<String>, icon: Icon) -> Self {
        Self {
            label: label.into(),
            icon: Some(icon),
            tone: None,
        }
    }

    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = Some(tone);
        self
    }
}

/// A summary's labelled fact, linking to `url` when it has one.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct SummaryFact {
    pub label: String,
    pub value: String,
    pub url: Option<String>,
}

impl SummaryFact {
    pub fn new(label: &str, value: impl Into<String>) -> Self {
        Self {
            label: label.to_owned(),
            value: value.into(),
            url: None,
        }
    }

    pub fn url(mut self, url: impl Into<String>) -> Self {
        self.url = Some(url.into());
        self
    }
}

/// A record a nested page belongs to, in its header's breadcrumbs after the sidebar entry's (a
/// sync log's source and its Sync Logs).
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct Crumb {
    pub title: String,
    pub href: String,
}

impl Crumb {
    pub fn new(title: impl Into<String>, href: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            href: href.into(),
        }
    }
}

/// An infolist entry on a record's page (Filament's `TextEntry`, a badge with `tone`, or a
/// boolean `IconEntry` when its value is a bool).
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct Detail {
    pub label: String,
    pub value: Value,
    pub tone: Option<Tone>,
}

impl Detail {
    pub fn text(label: &str, value: impl Into<String>) -> Self {
        Self {
            label: label.to_owned(),
            value: Value::String(value.into()),
            tone: None,
        }
    }

    pub fn badge(label: &str, value: impl Into<String>, tone: Tone) -> Self {
        Self {
            label: label.to_owned(),
            value: Value::String(value.into()),
            tone: Some(tone),
        }
    }

    pub fn boolean(label: &str, value: bool) -> Self {
        Self {
            label: label.to_owned(),
            value: Value::Bool(value),
            tone: None,
        }
    }
}

/// What a `Field::preview` opens: its heading, then whichever it has of a badged summary, a
/// notice, lists of items, and cards.
#[derive(Clone, Debug, Default, Serialize)]
pub struct PreviewPanel {
    pub heading: String,
    pub notice: Option<String>,
    pub badge: Option<PreviewBadge>,
    pub summary: Option<String>,
    pub lists: Vec<PreviewList>,
    pub cards: Vec<PreviewCard>,
}

/// One of a preview's cards: a title with a badge, a line under it, and details to expand
/// (multi-line text).
#[derive(Clone, Debug, Serialize)]
pub struct PreviewCard {
    pub title: String,
    pub badge: Option<PreviewBadge>,
    pub subtitle: Option<String>,
    pub details: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PreviewBadge {
    pub label: String,
    pub tone: Tone,
}

/// A titled list of a preview's items, `count` beside its title, `more` under it when the
/// list was cut short, its items ticked when `checked`.
#[derive(Clone, Debug, Serialize)]
pub struct PreviewList {
    pub title: String,
    pub count: Option<usize>,
    pub items: Vec<String>,
    pub checked: bool,
    pub more: Option<String>,
}

/// The regex tester (`RegexTesterAction`): a panel that tries a pattern on sample values from
/// `/regex-tester`, beside a text field (whose pattern it starts from, and may write back with
/// the replacement) or a list's label.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct RegexTester {
    /// The pattern's PHP flags.
    pub flags: String,
    /// Where "Load samples" reads from (`RegexTesterService::fetchSamplesForContext()`).
    pub samples: Option<String>,
    /// Or the field whose value names it, with `samples` as the fallback.
    pub samples_from: Option<String>,
    /// "Apply & Close" writes the pattern into the field (and the replacement into
    /// `replacement_field`), else it only closes.
    pub applies: bool,
    pub replacement_field: Option<String>,
    /// The values other fields must hold for it to show.
    pub visible_when: Vec<Condition>,
}

impl RegexTester {
    /// A tester whose samples come from a fixed context (empty for none).
    pub fn new(flags: &str, samples: &str) -> Self {
        Self {
            flags: flags.to_owned(),
            samples: (!samples.is_empty()).then(|| samples.to_owned()),
            samples_from: None,
            applies: false,
            replacement_field: None,
            visible_when: Vec::new(),
        }
    }

    /// Samples from the context `field` names, else `fallback`.
    pub fn samples_from(mut self, field: &str, fallback: &str) -> Self {
        self.samples_from = Some(field.to_owned());
        self.samples = Some(fallback.to_owned());
        self
    }

    /// "Apply & Close" sets the field's pattern, and `replacement` (when named) its
    /// replacement.
    pub fn applies(mut self, replacement: Option<&str>) -> Self {
        self.applies = true;
        self.replacement_field = replacement.map(str::to_owned);
        self
    }

    /// Shown only while `field` holds `value`.
    pub fn visible_when_equals(mut self, field: &str, value: impl Into<Value>) -> Self {
        self.visible_when.push(Condition {
            field: field.to_owned(),
            value: value.into(),
        });
        self
    }
}

/// A button beside a field (or on each item of a list) that posts some of the form's values
/// to `url`, which answers with a toast: a connection test, for instance. A list item's action
/// sends the item as `value` too.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct FieldAction {
    pub name: String,
    pub label: String,
    pub icon: Option<Icon>,
    pub tooltip: Option<String>,
    pub url: String,
    /// The form's fields it sends.
    pub sends: Vec<String>,
    /// The values other fields must hold for it to show.
    pub visible_when: Vec<Condition>,
    /// The dialog that asks before it posts (Filament's `requiresConfirmation()`).
    pub confirm: Option<Confirm>,
    /// Opens `url` instead of posting to it (Filament's `url()`), in a new tab when `new_tab`.
    pub link: bool,
    pub new_tab: bool,
}

impl FieldAction {
    pub fn new(name: &str, label: &str, url: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            label: label.to_owned(),
            icon: None,
            tooltip: None,
            url: url.into(),
            sends: Vec::new(),
            visible_when: Vec::new(),
            confirm: None,
            link: false,
            new_tab: false,
        }
    }

    /// A button that opens `url` (in a row of buttons), in a new tab when `new_tab`.
    pub fn link(name: &str, label: &str, url: impl Into<String>, new_tab: bool) -> Self {
        let mut action = Self::new(name, label, url);
        action.link = true;
        action.new_tab = new_tab;
        action
    }

    /// Asks first, in a dialog.
    pub fn confirm(mut self, title: &str, description: Option<&str>, submit_label: &str) -> Self {
        self.confirm = Some(Confirm {
            title: title.to_owned(),
            description: description.map(str::to_owned),
            submit_label: submit_label.to_owned(),
        });
        self
    }

    /// Shown only while `field` holds `value`.
    pub fn visible_when_equals(mut self, field: &str, value: impl Into<Value>) -> Self {
        self.visible_when.push(Condition {
            field: field.to_owned(),
            value: value.into(),
        });
        self
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn tooltip(mut self, tooltip: &str) -> Self {
        self.tooltip = Some(tooltip.to_owned());
        self
    }

    /// Sends these fields of the form.
    pub fn sends(mut self, fields: &[&str]) -> Self {
        self.sends = fields.iter().map(|field| (*field).to_owned()).collect();
        self
    }
}

/// A label a field takes while other fields hold their values.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct LabelVariant {
    pub when: Vec<Condition>,
    pub label: String,
}

/// A select's options while other fields hold their values.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct OptionsVariant {
    pub when: Vec<Condition>,
    pub options: Vec<Choice>,
}

/// A link beside a field's label, opened in a new tab.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct FieldLink {
    pub label: String,
    pub url: String,
}

/// A route that answers a select's options (a list of `Choice`s), sent the values of the fields
/// it follows as query parameters.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct OptionsSource {
    pub url: String,
    pub sends: Vec<String>,
}

/// Values a field sets on others when it changes: to `when`, or to anything without one.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct Effect {
    pub when: Option<Value>,
    pub set: BTreeMap<String, Value>,
    /// Only replaces a value that's empty or one this field's effects set (a default the
    /// user hasn't edited), keeping what the user typed.
    pub keeps_edits: bool,
}

/// Another field's value that shows a field.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct Condition {
    pub field: String,
    pub value: Value,
}

/// A field's width in its section's grid.
#[typescript]
#[derive(Clone, Copy, Debug, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnSpan {
    /// One column.
    #[default]
    One,
    /// Some columns (at most the section's).
    Columns(u8),
    /// The whole row (`columnSpanFull()`).
    Full,
}

/// What a field takes.
#[typescript]
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Input {
    Text {
        default: Option<String>,
    },
    Email {
        default: Option<String>,
    },
    /// A date (Filament's `DatePicker`), sent as `YYYY-MM-DD`.
    Date {
        default: Option<String>,
    },
    /// A date and time (Filament's `DateTimePicker` without seconds), sent as
    /// `YYYY-MM-DDTHH:MM`.
    Datetime {
        default: Option<String>,
    },
    Textarea {
        default: Option<String>,
    },
    /// Hidden text, with a button that shows it and, with `generate`, one that fills in a
    /// random password (`Str::password(16)`).
    /// `generate` adds a button that fills in a strong password, or with `url_safe` one of
    /// lowercase letters and numbers that fits in a stream URL (`PasswordGeneratorService`).
    Password {
        generate: bool,
        url_safe: bool,
    },
    Toggle {
        default: bool,
    },
    /// A number, between `min` and `max` when they're set: a whole one unless `step` allows
    /// fractions (Filament's `step()`).
    Number {
        default: Option<i64>,
        min: Option<i64>,
        max: Option<i64>,
        step: Option<f64>,
    },
    /// A cron expression, with the cron helper (`CronHelperAction`): its presets, and the
    /// description and next runs it fetches from `/cron-helper`.
    Cron {
        default: Option<String>,
        presets: Vec<Choice>,
    },
    /// Text to read, not a value (Filament's `Callout` and `Placeholder`).
    Display {
        content: String,
    },
    /// A designed summary of a title (an episode's details): its image, a line above its
    /// chips, its text and facts, and a value to copy.
    Summary {
        image: Option<String>,
        eyebrow: Option<String>,
        chips: Vec<SummaryChip>,
        body: Option<String>,
        facts: Vec<SummaryFact>,
        copy: Option<SummaryFact>,
    },
    /// An image to look at (`url`), else `empty` in its place.
    Image {
        url: Option<String>,
        empty: String,
    },
    Select {
        options: Vec<Choice>,
        default: Option<String>,
        /// Another field whose value (a list of [`Choice`]) replaces the options once it holds
        /// some (`options_from_field()`).
        options_field: Option<String>,
    },
    /// A boxed message (Filament's `Callout`), its lines kept.
    Callout {
        title: Option<String>,
        description: String,
        tone: Tone,
        /// A snippet drawn as code below the description (`callout_code()`).
        code: Option<String>,
    },
    /// A fact to read, in a panel: an icon, the fact (`value`, translated already), the field's
    /// help below it and its `action()` buttons.
    Panel {
        icon: Icon,
        value: String,
    },
    /// A row of buttons (Filament's `Actions` component).
    Actions {
        actions: Vec<FieldAction>,
    },
    /// A button that opens what `url` answers (a `PreviewPanel`), sent the fields it names
    /// (its own repeater card's, in a repeater) as query values.
    Preview {
        url: String,
        sends: Vec<String>,
        tooltip: Option<String>,
        /// Sent as a JSON POST (lists intact) rather than a query string.
        post: bool,
    },
    /// A list of records, each a card of `fields` in `columns` columns (Filament's relationship
    /// repeater), posted as a list of objects. Each card is titled by the first of its
    /// `item_label` fields that's filled, else `new_item_label`; new ones start as
    /// `item_defaults`. Its fields' `visible_when` may name the form's fields.
    Repeater {
        fields: Vec<Field>,
        columns: u8,
        add_label: String,
        item_label: Vec<String>,
        new_item_label: String,
        item_defaults: BTreeMap<String, Value>,
        item_action: Option<FieldAction>,
        /// Whether its cards can be reordered (by dragging, or with their arrows).
        reorderable: bool,
        /// Whether a card's title joins every filled `item_label` field (a select's by its
        /// option's label), rather than taking the first.
        item_label_joined: bool,
        /// A toggle that marks a card "(disabled)" in its title while off.
        disabled_by: Option<String>,
        /// Whether cards can be added and removed (Filament's `addable()` and `deletable()`).
        fixed: bool,
        /// Shows the add button only while every condition holds in the form (or the card
        /// the repeater sits in): Filament's `addable(fn (Get $get) => ...)`.
        addable_when: Vec<Condition>,
        /// Keeps a card whose own values hold every condition from being removed.
        kept_when: Vec<Condition>,
        /// Toggles drawn as switches in the card's header rather than its body.
        header_fields: Vec<String>,
        /// Whether cards start collapsed.
        collapsed: bool,
    },
    /// A list of text values the user adds, removes and reorders (Filament's `simple()`
    /// repeater), with an optional action on each item.
    List {
        default: Vec<String>,
        placeholder: Option<String>,
        max_items: Option<u8>,
        add_label: String,
        item_action: Option<FieldAction>,
    },
    /// Several of the options, searchable, posted as a list (Filament's `multiple()` select).
    MultiSelect {
        options: Vec<Choice>,
        default: Vec<String>,
        /// A "Clear all" beside the label, confirmed with this question.
        clearable: Option<String>,
        /// Whether the picked options keep an order the user sets (Filament's `reorderable()`),
        /// posted in it.
        reorderable: bool,
    },
    /// Several options found by searching the server (Filament's `getSearchResultsUsing()`):
    /// `url` answers `?search=` (with the `sends` fields as lists) with `[{value, label}]`.
    /// `labels` names the values already picked.
    SearchSelect {
        url: String,
        sends: Vec<String>,
        labels: BTreeMap<String, String>,
        /// One value at most (Filament's searchable select without `multiple()`).
        single: bool,
        /// Searched with a POST, its fields in the body: for one that sends a secret.
        post: bool,
        /// Its picks are ranked, and can be moved (Filament's reorderable simple repeater).
        reorderable: bool,
    },
    /// Values picked from a table in a dialog (Filament's `ModalTableSelect`), for lists too
    /// long for a dropdown: `url` answers a POST of a [`TableSelectQuery`] with a
    /// [`TableSelectPage`], searched, sorted, filtered by what's picked and paged on the server.
    /// `labels` names the values already picked.
    TableSelect {
        url: String,
        columns: Vec<TableSelectColumn>,
        labels: BTreeMap<String, String>,
        /// The button that opens the dialog, and the dialog's heading.
        button: String,
        heading: String,
        /// A "Clear all" beside the label, confirmed with this question.
        clearable: Option<String>,
    },
    /// Free text values, added with Tab or Return (Filament's `TagsInput`), with suggestions.
    Tags {
        default: Vec<String>,
        suggestions: Vec<String>,
    },
    /// One option, as a row of buttons with their icons (Filament's grouped `ToggleButtons`).
    /// The picked option's description is the field's help.
    Buttons {
        options: Vec<Choice>,
        default: Option<String>,
    },
    /// AIOStreams' manual stream picker: the streams `url` answers (`CandidateRow`s, fetched as
    /// it shows), each picked or not and dragged into order. Its value is the picked streams'
    /// keys, in order (the first plays, the rest are failovers).
    StreamPicker {
        url: String,
    },
    /// A file, of the types `accept` lists (`.zip`, `application/zip`). The form's value is the
    /// stored file's URL, if any. `preview` draws it as an image, else the default image it
    /// names, with a button that removes it, posting `remove_{name}` (Filament's image
    /// `FileUpload`, `openable()`).
    File {
        accept: Vec<String>,
        preview: Option<String>,
        /// The largest file it takes, checked before the upload starts.
        max_megabytes: Option<usize>,
    },
    /// A TMDB search (Filament's `TmdbSearchResults`): a query and year, searched through `url`
    /// (`?kind=&query=&year=`, answered with the results), whose picked result becomes the
    /// field's value (its TMDB ID) and submits the action. Its starting value may be
    /// `{query, year}`, the record's title and year.
    TmdbSearch {
        kind: String,
        url: String,
    },
    /// A checkbox per option, posted as a list of the checked values. `bulk_toggleable` adds
    /// "Select all" and "Deselect all" (Filament's `bulkToggleable()`).
    Checkboxes {
        options: Vec<Choice>,
        default: Vec<String>,
        bulk_toggleable: bool,
        /// A field of the form whose value is the options (a list of [`Choice`]), in place of
        /// `options`: for options an action finds (a server's libraries).
        options_field: Option<String>,
    },
    /// A value the form keeps and posts without drawing it (Filament's `Hidden`).
    Hidden {
        default: Value,
    },
    /// A managed setting, drawn as a row: its label and help on one side, and on the other how
    /// it's managed and, while it is, its value. The field's value is the mode picked from
    /// `modes`, `""` while unmanaged (`unmanaged` is that choice's label). The setting's value
    /// is `value_field`, a hidden field of the form beside it: a switch when `options` is empty,
    /// else a select of them, set to `default_value` when the setting becomes managed.
    Setting {
        modes: Vec<Choice>,
        unmanaged: String,
        value_field: String,
        options: Vec<Choice>,
        default_value: Value,
    },
}

/// A table select's column: `name` keys the rows' cells.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct TableSelectColumn {
    pub name: String,
    pub label: String,
    pub sortable: bool,
}

impl TableSelectColumn {
    pub fn new(name: &str, label: &str) -> Self {
        Self {
            name: name.to_owned(),
            label: label.to_owned(),
            sortable: false,
        }
    }

    pub fn sortable(mut self) -> Self {
        self.sortable = true;
        self
    }
}

/// Which rows a table select shows: all, or only the picked or unpicked ones (the
/// `FiltersBySelection` ternary filter).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picked {
    All,
    Only,
    Not,
}

/// A table select's request for a page of rows, with the values picked so far.
#[laravel::input]
#[validate(anyone)]
#[derive(Clone, Debug)]
pub struct TableSelectQuery {
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub sort: Option<String>,
    #[serde(default)]
    pub descending: bool,
    #[serde(default = "first_page")]
    pub page: u64,
    #[serde(default = "table_select_per_page")]
    pub per_page: u64,
    #[serde(default)]
    pub picked: Vec<String>,
    /// `only` or `not` (the picked rows, or the others), else all.
    #[serde(default)]
    pub show: Option<String>,
}

fn first_page() -> u64 {
    1
}

fn table_select_per_page() -> u64 {
    15
}

impl TableSelectQuery {
    /// The search term, trimmed, when there is one.
    pub fn search(&self) -> Option<&str> {
        self.search
            .as_deref()
            .map(str::trim)
            .filter(|search| !search.is_empty())
    }

    /// The column to sort by, when `sortable` allows it.
    pub fn sort_by<'a>(&self, sortable: &[&'a str]) -> Option<&'a str> {
        let sort = self.sort.as_deref()?;
        sortable.iter().copied().find(|column| *column == sort)
    }

    /// Which rows to show.
    pub fn picked(&self) -> Picked {
        match self.show.as_deref() {
            Some("only") => Picked::Only,
            Some("not") => Picked::Not,
            _ => Picked::All,
        }
    }

    /// The page size, one of the table's choices (Filament's `paginated([15, 25, 50, 100])`).
    pub fn per_page(&self) -> u64 {
        if [15, 25, 50, 100].contains(&self.per_page) {
            self.per_page
        } else {
            15
        }
    }
}

/// A row of a table select: its value, the label it's picked as, and its cells by column.
#[derive(Clone, Debug, Serialize)]
pub struct TableSelectRow {
    pub value: String,
    pub label: String,
    pub cells: BTreeMap<String, String>,
}

/// A page of a table select's rows.
#[derive(Clone, Debug, Serialize)]
pub struct TableSelectPage {
    pub rows: Vec<TableSelectRow>,
    pub total: u64,
}

/// A select's option.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct Choice {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
    pub icon: Option<Icon>,
}

impl Choice {
    pub fn new(value: &str, label: &str) -> Self {
        Self {
            value: value.to_owned(),
            label: label.to_owned(),
            description: None,
            icon: None,
        }
    }

    pub fn description(mut self, description: &str) -> Self {
        self.description = Some(description.to_owned());
        self
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }
}

impl Field {
    fn new(name: &str, label: &str, input: Input) -> Self {
        Self {
            name: name.to_owned(),
            label: label.to_owned(),
            help: None,
            required: false,
            presence: Vec::new(),
            input,
            visible_when: Vec::new(),
            hidden_when: Vec::new(),
            disabled: false,
            hint: None,
            note: None,
            info: None,
            label_variants: Vec::new(),
            placeholder_variants: Vec::new(),
            option_variants: Vec::new(),
            effects: Vec::new(),
            options_from: None,
            help_variants: Vec::new(),
            disabled_when: Vec::new(),
            link: None,
            suffix: None,
            placeholder: None,
            column_span: ColumnSpan::One,
            actions: Vec::new(),
            regex_tester: None,
            copyable: false,
            asset_picker: None,
            create_option: None,
            fieldset: None,
        }
    }

    /// A "Create" button beside the select's label that makes a new option in a dialog.
    pub fn create_option(mut self, create: CreateOption) -> Self {
        self.create_option = Some(create);
        self
    }

    /// Upload and Browse Library buttons beside the text input, which fill it with an image's
    /// URL from the asset library (`/asset-picker`).
    pub fn asset_picker(mut self) -> Self {
        self.asset_picker = Some(AssetPicker {
            accept: crate::media::assets::SAFE_IMAGE_MIME_TYPES.map(str::to_owned).to_vec(),
        });
        self
    }

    /// A button beside the text input that copies its value.
    pub fn copyable(mut self) -> Self {
        self.copyable = true;
        self
    }

    /// The regex tester beside it.
    pub fn regex_tester(mut self, tester: RegexTester) -> Self {
        self.regex_tester = Some(tester);
        self
    }

    /// A button beside the input.
    pub fn action(mut self, action: FieldAction) -> Self {
        self.actions.push(action);
        self
    }

    /// Takes `columns` of its section's columns.
    pub fn column_span(mut self, columns: u8) -> Self {
        self.column_span = ColumnSpan::Columns(columns);
        self
    }

    /// Takes its section's whole row.
    pub fn column_span_full(mut self) -> Self {
        self.column_span = ColumnSpan::Full;
        self
    }

    /// A whole number between `min` and `max`.
    pub fn number(name: &str, label: &str, min: Option<i64>, max: Option<i64>) -> Self {
        Self::new(
            name,
            label,
            Input::Number {
                default: None,
                min,
                max,
                step: None,
            },
        )
    }

    /// A number input's step (`0.1` takes fractions); whole numbers by default.
    pub fn step(mut self, value: f64) -> Self {
        if let Input::Number { step, .. } = &mut self.input {
            *step = Some(value);
        }
        self
    }

    /// A cron expression, with the cron helper beside its label.
    pub fn cron(name: &str, label: &str) -> Self {
        let presets = crate::support::cron::PRESETS
            .iter()
            .map(|(value, label)| Choice {
                value: (*value).to_owned(),
                label: (*label).to_owned(),
                description: None,
                icon: None,
            })
            .collect();
        Self::new(name, label, Input::Cron { default: None, presets })
    }

    /// Text to read.
    /// An image shown in a dialog (`url`), or `empty` when there's none.
    pub fn image(name: &str, label: &str, url: Option<String>, empty: &str) -> Self {
        Self::new(
            name,
            label,
            Input::Image {
                url,
                empty: empty.to_owned(),
            },
        )
    }

    /// A designed summary of a title (`Input::Summary`), drawn without a label.
    pub fn summary(
        name: &str,
        image: Option<String>,
        eyebrow: Option<String>,
        chips: Vec<SummaryChip>,
        body: Option<String>,
        facts: Vec<SummaryFact>,
        copy: Option<SummaryFact>,
    ) -> Self {
        Self::new(
            name,
            "",
            Input::Summary {
                image,
                eyebrow,
                chips,
                body,
                facts,
                copy,
            },
        )
    }

    pub fn display(name: &str, label: &str, content: impl Into<String>) -> Self {
        Self::new(
            name,
            label,
            Input::Display {
                content: content.into(),
            },
        )
    }

    pub fn hint(mut self, hint: &str) -> Self {
        self.hint = Some(hint.to_owned());
        self
    }

    /// Plain text beside the label (Filament's text `hint()`).
    pub fn note(mut self, note: &str) -> Self {
        self.note = Some(note.to_owned());
        self
    }

    pub fn suffix(mut self, suffix: impl Into<String>) -> Self {
        self.suffix = Some(suffix.into());
        self
    }

    pub fn placeholder(mut self, placeholder: &str) -> Self {
        self.placeholder = Some(placeholder.to_owned());
        self
    }

    pub fn text(name: &str, label: &str) -> Self {
        Self::new(name, label, Input::Text { default: None })
    }

    pub fn email(name: &str, label: &str) -> Self {
        Self::new(name, label, Input::Email { default: None })
    }

    pub fn date(name: &str, label: &str) -> Self {
        Self::new(name, label, Input::Date { default: None })
    }

    pub fn datetime(name: &str, label: &str) -> Self {
        Self::new(name, label, Input::Datetime { default: None })
    }

    pub fn textarea(name: &str, label: &str) -> Self {
        Self::new(name, label, Input::Textarea { default: None })
    }

    pub fn password(name: &str, label: &str) -> Self {
        Self::new(
            name,
            label,
            Input::Password {
                generate: false,
                url_safe: false,
            },
        )
    }

    pub fn toggle(name: &str, label: &str) -> Self {
        Self::new(name, label, Input::Toggle { default: false })
    }

    pub fn select(name: &str, label: &str, options: impl IntoIterator<Item = (String, String)>) -> Self {
        let options = options
            .into_iter()
            .map(|(value, label)| Choice {
                value,
                label,
                description: None,
                icon: None,
            })
            .collect();
        Self::new(
            name,
            label,
            Input::Select {
                options,
                default: None,
                options_field: None,
            },
        )
    }

    /// A value kept and posted, not drawn (Filament's `Hidden`).
    pub fn hidden(name: &str, default: Value) -> Self {
        Self::new(name, "", Input::Hidden { default })
    }

    /// Checkboxes over `(value, label, description)` options.
    pub fn checkboxes(
        name: &str,
        label: &str,
        options: impl IntoIterator<Item = (String, String, Option<String>)>,
    ) -> Self {
        let options = options
            .into_iter()
            .map(|(value, label, description)| Choice {
                value,
                label,
                description,
                icon: None,
            })
            .collect();
        Self::new(
            name,
            label,
            Input::Checkboxes {
                options,
                default: Vec::new(),
                bulk_toggleable: false,
                options_field: None,
            },
        )
    }

    /// Several of `options`, searchable.
    pub fn multi_select(name: &str, label: &str, options: Vec<Choice>) -> Self {
        Self::new(
            name,
            label,
            Input::MultiSelect {
                options,
                default: Vec::new(),
                clearable: None,
                reorderable: false,
            },
        )
    }

    /// Adds "Clear all" to a multi-select or table select, confirmed with `question`.
    pub fn clearable(mut self, question: &str) -> Self {
        if let Input::MultiSelect { clearable, .. } | Input::TableSelect { clearable, .. } = &mut self.input {
            *clearable = Some(question.to_owned());
        }
        self
    }

    /// Several options searched for at `url`, which is sent the `sends` fields, with the picked
    /// values' `labels`.
    pub fn search_select(
        name: &str,
        label: &str,
        url: impl Into<String>,
        sends: &[&str],
        labels: BTreeMap<String, String>,
    ) -> Self {
        Self::new(
            name,
            label,
            Input::SearchSelect {
                url: url.into(),
                sends: sends.iter().map(|field| (*field).to_owned()).collect(),
                labels,
                single: false,
                post: false,
                reorderable: false,
            },
        )
    }

    /// A search select that searches with a POST, keeping the fields it sends (a password)
    /// out of the URL.
    pub fn search_by_post(mut self) -> Self {
        if let Input::SearchSelect { post, .. } = &mut self.input {
            *post = true;
        }
        self
    }

    /// A search select that holds one value at most, still posted as a list.
    pub fn single(mut self) -> Self {
        if let Input::SearchSelect { single, .. } = &mut self.input {
            *single = true;
        }
        self
    }

    /// Several values picked from a table in a dialog that `url` pages (a [`TableSelectQuery`]
    /// answered with a [`TableSelectPage`]), opened with `button` under `heading`, with the
    /// picked values' `labels`. The table's first column is the value's label.
    pub fn table_select(
        name: &str,
        label: &str,
        url: impl Into<String>,
        columns: Vec<TableSelectColumn>,
        labels: BTreeMap<String, String>,
        button: &str,
        heading: &str,
    ) -> Self {
        Self::new(
            name,
            label,
            Input::TableSelect {
                url: url.into(),
                columns,
                labels,
                button: button.to_owned(),
                heading: heading.to_owned(),
                clearable: None,
            },
        )
    }

    /// Free text values, with `suggestions`.
    pub fn tags(name: &str, label: &str, suggestions: &[&str]) -> Self {
        Self::new(
            name,
            label,
            Input::Tags {
                default: Vec::new(),
                suggestions: suggestions.iter().map(|suggestion| (*suggestion).to_owned()).collect(),
            },
        )
    }

    /// An explanation beside the label.
    pub fn info(mut self, info: &str) -> Self {
        self.info = Some(info.to_owned());
        self
    }

    /// Its placeholder is `placeholder` while `field` holds `value`.
    pub fn placeholder_when(mut self, field: &str, value: impl Into<Value>, placeholder: &str) -> Self {
        self.placeholder_variants.push(LabelVariant {
            when: vec![Condition {
                field: field.to_owned(),
                value: value.into(),
            }],
            label: placeholder.to_owned(),
        });
        self
    }

    /// Offers `options` while `field` holds `value`.
    pub fn options_when(mut self, field: &str, value: impl Into<Value>, options: Vec<Choice>) -> Self {
        self.option_variants.push(OptionsVariant {
            when: vec![Condition {
                field: field.to_owned(),
                value: value.into(),
            }],
            options,
        });
        self
    }

    /// Offers `options` while every one of `conditions` holds.
    pub fn options_when_all(mut self, conditions: &[(&str, Value)], options: Vec<Choice>) -> Self {
        self.option_variants.push(OptionsVariant {
            when: conditions
                .iter()
                .map(|(field, value)| Condition {
                    field: (*field).to_owned(),
                    value: value.clone(),
                })
                .collect(),
            options,
        });
        self
    }

    /// Takes a select's options from `url`, sent the `sends` fields (of its own repeater item, in
    /// a repeater), fetched again when one of them changes.
    pub fn options_from(mut self, url: impl Into<String>, sends: &[&str]) -> Self {
        self.options_from = Some(OptionsSource {
            url: url.into(),
            sends: sends.iter().map(|name| (*name).to_owned()).collect(),
        });
        self
    }

    /// Sets `values` on other fields when it changes to `when` (or to anything, without one).
    pub fn sets_on_change(mut self, when: Option<Value>, values: &[(&str, Value)]) -> Self {
        self.effects.push(Effect {
            when,
            set: values
                .iter()
                .map(|(field, value)| ((*field).to_owned(), value.clone()))
                .collect(),
            keeps_edits: false,
        });
        self
    }

    /// `sets_on_change`, replacing only a value that's empty or one of this field's effects'
    /// own (an untouched default), so what the user typed stays.
    pub fn sets_defaults_on_change(mut self, when: Option<Value>, values: &[(&str, Value)]) -> Self {
        self = self.sets_on_change(when, values);
        if let Some(effect) = self.effects.last_mut() {
            effect.keeps_edits = true;
        }
        self
    }

    /// Helped by `help` while every one of `conditions` holds (the first that holds winning).
    pub fn help_when_all(mut self, conditions: &[(&str, Value)], help: &str) -> Self {
        self.help_variants.push(LabelVariant {
            when: conditions
                .iter()
                .map(|(field, value)| Condition {
                    field: (*field).to_owned(),
                    value: value.clone(),
                })
                .collect(),
            label: help.to_owned(),
        });
        self
    }

    /// Can't be changed while `field` holds `value`.
    pub fn disabled_when(mut self, field: &str, value: impl Into<Value>) -> Self {
        self.disabled_when.push(Condition {
            field: field.to_owned(),
            value: value.into(),
        });
        self
    }

    /// A link labeled `label` beside the label, to `url`.
    pub fn link(mut self, label: &str, url: &str) -> Self {
        self.link = Some(FieldLink {
            label: label.to_owned(),
            url: url.to_owned(),
        });
        self
    }

    /// Labeled `label` while `field` holds `value`.
    pub fn label_when(mut self, field: &str, value: impl Into<Value>, label: &str) -> Self {
        self.label_variants.push(LabelVariant {
            when: vec![Condition {
                field: field.to_owned(),
                value: value.into(),
            }],
            label: label.to_owned(),
        });
        self
    }

    /// A list of text values, at most `max_items`.
    pub fn list(name: &str, label: &str, add_label: &str, max_items: Option<u8>) -> Self {
        Self::new(
            name,
            label,
            Input::List {
                default: Vec::new(),
                placeholder: None,
                max_items,
                add_label: add_label.to_owned(),
                item_action: None,
            },
        )
    }

    /// An action on each item of a list or repeater field.
    pub fn item_action(mut self, action: FieldAction) -> Self {
        if let Input::List { item_action, .. } | Input::Repeater { item_action, .. } = &mut self.input {
            *item_action = Some(action);
        }
        self
    }

    /// A boxed message (`tone` `Warning` or `Info`).
    pub fn callout(name: &str, title: Option<&str>, description: impl Into<String>, tone: Tone) -> Self {
        Self::new(
            name,
            title.unwrap_or_default(),
            Input::Callout {
                title: title.map(str::to_owned),
                description: description.into(),
                tone,
                code: None,
            },
        )
    }

    /// Adds a snippet of code (a config file's lines) below a callout's description.
    pub fn callout_code(mut self, snippet: impl Into<String>) -> Self {
        if let Input::Callout { code, .. } = &mut self.input {
            *code = Some(snippet.into());
        }
        self
    }

    /// A panel showing a fact that isn't a setting: `value` (translated already) beside its icon,
    /// with the `help()` below it and a button for each `action()`. A warning is a `callout`.
    pub fn panel(name: &str, icon: Icon, value: impl Into<String>) -> Self {
        Self::new(
            name,
            "",
            Input::Panel {
                icon,
                value: value.into(),
            },
        )
        .column_span_full()
    }

    /// A row of buttons.
    pub fn buttons_row(name: &str, actions: Vec<FieldAction>) -> Self {
        Self::new(name, "", Input::Actions { actions })
    }

    /// A button that opens the `PreviewPanel` at `url`, sent the `sends` fields.
    pub fn preview(name: &str, label: &str, url: impl Into<String>, sends: &[&str], tooltip: &str) -> Self {
        Self::new(
            name,
            label,
            Input::Preview {
                url: url.into(),
                sends: sends.iter().map(|field| (*field).to_owned()).collect(),
                tooltip: (!tooltip.is_empty()).then(|| tooltip.to_owned()),
                post: false,
            },
        )
    }

    /// Sends a preview's fields as a JSON POST, keeping lists whole.
    pub fn preview_by_post(mut self) -> Self {
        if let Input::Preview { post, .. } = &mut self.input {
            *post = true;
        }
        self
    }

    /// A list of records, each a card of `fields`, at `columns` columns.
    pub fn repeater(name: &str, label: &str, fields: Vec<Field>, columns: u8) -> Self {
        Self::new(
            name,
            label,
            Input::Repeater {
                fields,
                columns: columns.clamp(1, 4),
                add_label: "Add".to_owned(),
                item_label: Vec::new(),
                new_item_label: "New".to_owned(),
                item_defaults: BTreeMap::new(),
                item_action: None,
                reorderable: false,
                item_label_joined: false,
                disabled_by: None,
                fixed: false,
                addable_when: Vec::new(),
                kept_when: Vec::new(),
                header_fields: Vec::new(),
                collapsed: false,
            },
        )
    }

    /// Draws a repeater's toggles named here as switches in each card's header, beside its
    /// title, so a card of a few switches reads as one line.
    pub fn header_fields(mut self, names: &[&str]) -> Self {
        if let Input::Repeater { header_fields, .. } = &mut self.input {
            *header_fields = names.iter().map(|name| (*name).to_owned()).collect();
        }
        self
    }

    /// Starts a repeater's cards collapsed (Filament's `collapsed()`).
    pub fn collapsed(mut self) -> Self {
        if let Input::Repeater { collapsed, .. } = &mut self.input {
            *collapsed = true;
        }
        self
    }

    /// A repeater whose cards can't be added or removed, only edited (and reordered).
    pub fn fixed(mut self) -> Self {
        if let Input::Repeater { fixed, .. } = &mut self.input {
            *fixed = true;
        }
        self
    }

    /// Shows a repeater's add button only while `field` holds `value` (or, given a list, any
    /// of its values) in the form, or in the card the repeater sits in.
    pub fn addable_when(mut self, field: &str, value: Value) -> Self {
        if let Input::Repeater { addable_when, .. } = &mut self.input {
            addable_when.push(Condition {
                field: field.to_owned(),
                value,
            });
        }
        self
    }

    /// Keeps a repeater's card from being removed while its own `field` holds `value`.
    pub fn kept_when(mut self, field: &str, value: Value) -> Self {
        if let Input::Repeater { kept_when, .. } = &mut self.input {
            kept_when.push(Condition {
                field: field.to_owned(),
                value,
            });
        }
        self
    }

    /// A repeater's add button, the fields its cards are titled by (the first filled) and
    /// the title of a card with none, and its new cards' values.
    pub fn repeater_items(
        mut self,
        add: &str,
        label_fields: &[&str],
        new_label: &str,
        defaults: BTreeMap<String, Value>,
    ) -> Self {
        if let Input::Repeater {
            add_label,
            item_label,
            new_item_label,
            item_defaults,
            ..
        } = &mut self.input
        {
            *add_label = add.to_owned();
            *item_label = label_fields.iter().map(|field| (*field).to_owned()).collect();
            *new_item_label = new_label.to_owned();
            *item_defaults = defaults;
        }
        self
    }

    /// Lets a repeater's cards, or a multi-select's or search select's picks, be reordered.
    pub fn reorderable(mut self) -> Self {
        if let Input::Repeater { reorderable, .. }
        | Input::MultiSelect { reorderable, .. }
        | Input::SearchSelect { reorderable, .. } = &mut self.input
        {
            *reorderable = true;
        }
        self
    }

    /// Titles a repeater's cards by every filled `item_label` field, joined.
    pub fn item_label_joined(mut self) -> Self {
        if let Input::Repeater { item_label_joined, .. } = &mut self.input {
            *item_label_joined = true;
        }
        self
    }

    /// Marks a repeater's card "(disabled)" while its `toggle` is off.
    pub fn disabled_by(mut self, toggle: &str) -> Self {
        if let Input::Repeater { disabled_by, .. } = &mut self.input {
            *disabled_by = Some(toggle.to_owned());
        }
        self
    }

    /// Hidden while every one of `conditions` holds.
    pub fn hidden_when_all(mut self, conditions: &[(&str, Value)]) -> Self {
        self.hidden_when = conditions
            .iter()
            .map(|(field, value)| Condition {
                field: (*field).to_owned(),
                value: value.clone(),
            })
            .collect();
        self
    }

    /// Shown but not editable.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// One of `options`, as a row of buttons.
    pub fn buttons(name: &str, label: &str, options: Vec<Choice>) -> Self {
        Self::new(name, label, Input::Buttons { options, default: None })
    }

    /// A managed setting's row (see [`Input::Setting`]); its value is `value_field`, which the
    /// form needs as a [`Field::hidden`] of its own, shown while the setting is managed.
    pub fn setting(
        name: &str,
        label: &str,
        value_field: &str,
        modes: Vec<Choice>,
        unmanaged: &str,
        options: Vec<Choice>,
        default_value: Value,
    ) -> Self {
        Self::new(
            name,
            label,
            Input::Setting {
                modes,
                unmanaged: unmanaged.to_owned(),
                value_field: value_field.to_owned(),
                options,
                default_value,
            },
        )
    }

    /// AIOStreams' manual stream picker over the streams `url` answers.
    pub fn stream_picker(name: &str, label: &str, url: impl Into<String>) -> Self {
        Self::new(name, label, Input::StreamPicker { url: url.into() })
    }

    /// A TMDB search of `kind` (`movie` or `tv`) through `url`, whose pick is the field's value.
    pub fn tmdb_search(name: &str, label: &str, kind: &str, url: impl Into<String>) -> Self {
        Self::new(
            name,
            label,
            Input::TmdbSearch {
                kind: kind.to_owned(),
                url: url.into(),
            },
        )
    }

    pub fn file(name: &str, label: &str, accept: &[&str]) -> Self {
        let accept = accept.iter().map(|kind| (*kind).to_owned()).collect();
        Self::new(
            name,
            label,
            Input::File {
                accept,
                preview: None,
                max_megabytes: None,
            },
        )
    }

    /// Draws a file field's stored file as an image, or `default` while there's none, and lets
    /// it be removed.
    pub fn image_preview(mut self, default: &str) -> Self {
        if let Input::File { preview, .. } = &mut self.input {
            *preview = Some(default.to_owned());
        }
        self
    }

    /// Takes files up to `UPLOAD_MAX_MB`, for a route with the `uploads` limits.
    pub fn large_upload(mut self) -> Self {
        if let Input::File { max_megabytes, .. } = &mut self.input {
            *max_megabytes = Some(crate::config::editor().upload_max_megabytes());
        }
        self
    }

    pub fn help(mut self, help: &str) -> Self {
        self.help = Some(help.to_owned());
        self
    }

    /// Marks the field required by hand, for a form built from data rather than an input type
    /// (a plugin's settings, from its manifest). Every other form declares its rules on the
    /// type it validates and reads them with `rules_from`.
    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }

    /// The text a text, email, textarea or select field starts with.
    /// The options a multi-select or checkbox list starts with picked.
    pub fn defaults(mut self, values: &[&str]) -> Self {
        if let Input::MultiSelect { default, .. } | Input::Checkboxes { default, .. } = &mut self.input {
            *default = values.iter().map(|value| (*value).to_owned()).collect();
        }
        self
    }

    pub fn default(mut self, value: &str) -> Self {
        match &mut self.input {
            Input::Text { default }
            | Input::Email { default }
            | Input::Date { default }
            | Input::Datetime { default }
            | Input::Textarea { default }
            | Input::Select { default, .. }
            | Input::Buttons { default, .. }
            | Input::Cron { default, .. } => *default = Some(value.to_owned()),
            Input::Number { default, .. } if let Ok(number) = value.parse() => *default = Some(number),
            Input::MultiSelect { default, .. } => *default = vec![value.to_owned()],
            Input::Password { .. }
            | Input::Toggle { .. }
            | Input::Number { .. }
            | Input::Display { .. }
            | Input::Summary { .. }
            | Input::Image { .. }
            | Input::File { .. }
            | Input::TmdbSearch { .. }
            | Input::StreamPicker { .. }
            | Input::List { .. }
            | Input::Callout { .. }
            | Input::Panel { .. }
            | Input::Actions { .. }
            | Input::Preview { .. }
            | Input::Repeater { .. }
            | Input::Tags { .. }
            | Input::SearchSelect { .. }
            | Input::TableSelect { .. }
            | Input::Checkboxes { .. }
            | Input::Hidden { .. }
            | Input::Setting { .. } => {}
        }
        self
    }

    /// A checkbox field's options, read from another field's value (a list of [`Choice`]); a
    /// select's, once that value holds some (its own options until then, such as the saved
    /// value alone before a connection test lists the rest).
    pub fn options_from_field(mut self, field: &str) -> Self {
        match &mut self.input {
            Input::Checkboxes { options_field, .. } | Input::Select { options_field, .. } => {
                *options_field = Some(field.to_owned());
            }
            _ => {}
        }
        self
    }

    /// A checkbox field's "Select all" and "Deselect all".
    pub fn bulk_toggleable(mut self) -> Self {
        if let Input::Checkboxes { bulk_toggleable, .. } = &mut self.input {
            *bulk_toggleable = true;
        }
        self
    }

    /// A password field's "Generate" button.
    pub fn generate(mut self) -> Self {
        if let Input::Password { generate, .. } = &mut self.input {
            *generate = true;
        }
        self
    }

    /// A generate button for a password that goes in stream URLs: lowercase letters and
    /// numbers only.
    pub fn generate_url_safe(mut self) -> Self {
        if let Input::Password { generate, url_safe } = &mut self.input {
            *generate = true;
            *url_safe = true;
        }
        self
    }

    /// Shown only while the `toggle` field is on (and any other conditions hold).
    pub fn visible_when(self, toggle: &str) -> Self {
        self.visible_when_equals(toggle, true)
    }

    /// Shown only while `field` holds `value` (and any other conditions hold); a list of
    /// values holds while the field holds any of them.
    pub fn visible_when_equals(mut self, field: &str, value: impl Into<Value>) -> Self {
        self.visible_when.push(Condition {
            field: field.to_owned(),
            value: value.into(),
        });
        self
    }

    /// A toggle field's starting value.
    pub fn on(mut self) -> Self {
        if let Input::Toggle { default } = &mut self.input {
            *default = true;
        }
        self
    }
}

/// A conditional presence rule a field's input type declares, by its name and parameters as the
/// rule spells them (`required_without` and `["uploads"]`).
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct Presence {
    pub rule: String,
    pub parameters: Vec<Value>,
}

/// The conditional presence rules a form marks a field required by while they hold. The other
/// rules are checked by the handler (and by a create wizard's Next, through Precognition).
const PRESENCE_RULES: [&str; 8] = [
    "required_if",
    "required_unless",
    "required_with",
    "required_with_all",
    "required_without",
    "required_without_all",
    "required_if_accepted",
    "required_if_declined",
];

/// An input type's declared rules, by field path (`profiles.*.name`).
fn declared_rules<T: Validate>() -> HashMap<String, Vec<Rule>> {
    T::declared_rules().declared().into_iter().collect()
}

/// Marks `fields` required as `T` declares them, each by its name.
fn apply_declared<'a, T: Validate>(fields: impl IntoIterator<Item = &'a mut Field>) {
    let rules = declared_rules::<T>();
    for field in fields {
        let path = field.name.clone();
        field.apply_rules(&path, &rules);
    }
}

impl Field {
    /// Marks the field required as `rules` declare it at `path`, and its repeater's item fields
    /// as they're declared under `path.*.`.
    fn apply_rules(&mut self, path: &str, rules: &HashMap<String, Vec<Rule>>) {
        for rule in rules.get(path).into_iter().flatten() {
            if rule.name() == "required" {
                self.required = true;
            } else if PRESENCE_RULES.contains(&rule.name()) {
                self.presence.push(Presence {
                    rule: rule.name().to_owned(),
                    parameters: rule.parameters(),
                });
            }
        }
        if let Input::Repeater { fields, .. } = &mut self.input {
            for item in fields {
                let item_path = format!("{path}.*.{}", item.name);
                item.apply_rules(&item_path, rules);
            }
        }
    }
}

/// A record's form page (Filament's create and edit pages): tabs of sections of fields,
/// filled with the record's `values`, sent to `url`. A field hidden by `visible_when` isn't
/// sent, so the handler leaves its column as it was.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct Form {
    pub url: String,
    pub method: Method,
    pub tabs: Vec<FormTab>,
    pub values: BTreeMap<String, Value>,
    pub submit_label: String,
}

/// A form page's tab.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct FormTab {
    /// Its `?tab=` in the URL.
    pub name: String,
    pub label: String,
    pub icon: Option<Icon>,
    pub sections: Vec<FormSection>,
}

/// A titled group of a tab's fields.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct FormSection {
    pub label: Option<String>,
    /// The values other fields must hold for the section to show. Its fields carry them too,
    /// so a hidden section's fields aren't sent.
    pub visible_when: Vec<Condition>,
    /// The values that hide it while every one is held, as its fields' do.
    pub hidden_when: Vec<Condition>,
    pub description: Option<String>,
    /// Its grid's columns on wider screens (Filament's `columns()`); one on narrow ones.
    pub columns: u8,
    /// Its header folds it away (Filament's `collapsible()`), open to start with.
    pub collapsible: bool,
    pub fields: Vec<Field>,
}

/// Related fields boxed together under a title inside a section or a dialog (Filament's
/// `Fieldset`): a toggle's own options, or one of several parts of a long section. The form sees
/// plain fields, each naming its fieldset, so saving and rules don't change; the box hides with
/// its last visible field.
pub struct Fieldset {
    head: FieldsetHead,
    fields: Vec<Field>,
}

/// A fieldset's title, and how its fields are laid out.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct FieldsetHead {
    pub label: String,
    pub description: Option<String>,
    /// Its own grid's columns on wider screens, as a section's.
    pub columns: u8,
}

impl Fieldset {
    pub fn new(label: &str, fields: Vec<Field>) -> Self {
        Self {
            head: FieldsetHead {
                label: label.to_owned(),
                description: None,
                columns: 1,
            },
            fields,
        }
    }

    pub fn description(mut self, description: &str) -> Self {
        self.head.description = Some(description.to_owned());
        self
    }

    /// Lays its fields out in `columns` columns (at most four).
    pub fn columns(mut self, columns: u8) -> Self {
        self.head.columns = columns.clamp(1, 4);
        self
    }

    /// Shown only while the `toggle` is on.
    pub fn visible_when(self, toggle: &str) -> Self {
        self.visible_when_equals(toggle, true)
    }

    /// Shown only while `field` holds `value`.
    pub fn visible_when_equals(mut self, field: &str, value: impl Into<Value>) -> Self {
        show_while(&mut self.fields, field, &value.into());
        self
    }

    /// Hidden while every one of `conditions` holds; its fields mustn't have conditions of
    /// their own.
    pub fn hidden_when_all(mut self, conditions: &[(&str, Value)]) -> Self {
        hide_while_all(&mut self.fields, conditions);
        self
    }

    /// Its fields, each naming it (for an action's dialog).
    pub fn into_fields(self) -> Vec<Field> {
        let Self { head, mut fields } = self;
        for field in &mut fields {
            field.fieldset = Some(head.clone());
        }
        fields
    }
}

/// Shows each field only while `field` holds `value`.
fn show_while(fields: &mut [Field], field: &str, value: &Value) -> Condition {
    let condition = Condition {
        field: field.to_owned(),
        value: value.clone(),
    };
    for item in fields {
        item.visible_when.push(condition.clone());
    }
    condition
}

/// Hides each field while every one of `conditions` holds.
fn hide_while_all(fields: &mut [Field], conditions: &[(&str, Value)]) -> Vec<Condition> {
    let conditions: Vec<Condition> = conditions
        .iter()
        .map(|(field, value)| Condition {
            field: (*field).to_owned(),
            value: value.clone(),
        })
        .collect();
    for field in fields {
        debug_assert!(field.hidden_when.is_empty(), "{} has its own hidden_when", field.name);
        field.hidden_when.clone_from(&conditions);
    }
    conditions
}

impl Form {
    /// Marks each field required, or required while other fields hold values, as `T`, an input
    /// type the form's handler validates, declares it: the rules live on the input, once, and the
    /// form shows them. A form whose handler validates several types calls it for each.
    #[must_use]
    pub fn rules_from<T: Validate>(mut self) -> Self {
        apply_declared::<T>(
            self.tabs
                .iter_mut()
                .flat_map(|tab| &mut tab.sections)
                .flat_map(|section| &mut section.fields),
        );
        self
    }
}

impl FormTab {
    pub fn new(name: &str, label: &str, sections: Vec<FormSection>) -> Self {
        Self {
            name: name.to_owned(),
            label: label.to_owned(),
            icon: None,
            sections,
        }
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }
}

impl FormSection {
    pub fn new(label: Option<&str>, fields: Vec<Field>) -> Self {
        Self {
            label: label.map(str::to_owned),
            visible_when: Vec::new(),
            hidden_when: Vec::new(),
            description: None,
            columns: 1,
            collapsible: false,
            fields,
        }
    }

    pub fn description(mut self, description: &str) -> Self {
        self.description = Some(description.to_owned());
        self
    }

    /// Hidden while every one of `conditions` holds (Filament's `hidden(! a && ! b)`), as are
    /// its fields, which mustn't have conditions of their own.
    pub fn hidden_when_all(mut self, conditions: &[(&str, Value)]) -> Self {
        self.hidden_when = hide_while_all(&mut self.fields, conditions);
        self
    }

    /// Shown only while the `toggle` is on, as are its fields.
    pub fn visible_when(self, toggle: &str) -> Self {
        self.visible_when_equals(toggle, true)
    }

    /// Shown only while `field` holds `value`, as are its fields.
    pub fn visible_when_equals(mut self, field: &str, value: impl Into<Value>) -> Self {
        let condition = show_while(&mut self.fields, field, &value.into());
        self.visible_when.push(condition);
        self
    }

    /// Lays its fields out in `columns` columns (at most four).
    pub fn columns(mut self, columns: u8) -> Self {
        self.columns = columns.clamp(1, 4);
        self
    }

    /// Adds a fieldset after the fields it has. Conditions put on the section go after these.
    pub fn fieldset(mut self, fieldset: Fieldset) -> Self {
        self.fields.extend(fieldset.into_fields());
        self
    }

    /// Adds fields after a fieldset.
    pub fn then(mut self, fields: Vec<Field>) -> Self {
        self.fields.extend(fields);
        self
    }

    /// Lets its header fold it away (Filament's `collapsible()`).
    pub fn collapsible(mut self) -> Self {
        self.collapsible = true;
        self
    }
}

/// The toast the next page shows (`flash.toast`): a title, and a line under it.
#[derive(Serialize)]
pub struct Toast<'a> {
    #[serde(rename = "type")]
    pub kind: &'a str,
    pub message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<&'a str>,
    /// Stays until it's dismissed (Filament's `persistent()`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub persistent: bool,
}

/// Flash a toast for the page the action redirects back to.
pub fn toast(kind: &str, message: &str, description: Option<&str>) -> laravel::Result<()> {
    inertia::flash(
        "toast",
        Toast {
            kind,
            message,
            description,
            persistent: false,
        },
    )?;
    Ok(())
}

/// Values a `FieldAction` writes back into the form, by path (`profiles.2.max_streams`), as
/// Filament's `$set()` or `$component->state()` did.
pub fn fill_form(values: BTreeMap<String, Value>) -> laravel::Result<()> {
    inertia::flash("form_state", values)?;
    Ok(())
}

/// A toast that stays until it's dismissed, its description's lines kept.
pub fn persistent_toast(kind: &str, message: &str, description: Option<&str>) -> laravel::Result<()> {
    inertia::flash(
        "toast",
        Toast {
            kind,
            message,
            description,
            persistent: true,
        },
    )?;
    Ok(())
}

/// The routes of the kit's own field helpers: the cron helper, the regex tester and the asset
/// picker.
pub(super) fn routes(route: &mut Router) {
    route.get("/asset-picker", asset_picker::search);
    route.post("/asset-picker", asset_picker::upload);
    route.get("/cron-helper", cron_helper::show);
    route.get("/regex-tester", regex_tester::test);
    route.get("/regex-tester/samples", regex_tester::samples);
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering;

    use super::{Direction, Listing, SortKey, TableQuery, natural};

    #[test]
    fn sorts_digit_runs_as_numbers() {
        assert_eq!(natural("backup-9.zip", "backup-10.zip"), Ordering::Less);
        assert_eq!(natural("a2", "a2"), Ordering::Equal);
        assert_eq!(natural("b", "a10"), Ordering::Greater);
    }

    #[test]
    fn searches_sorts_and_pages() {
        let items: Vec<(String, u64)> = (1..=30).map(|n| (format!("item-{n}"), n)).collect();
        let listing = || Listing {
            items: items.clone(),
            searchable: |item: &(String, u64)| item.0.clone(),
            sort_key: |item: &(String, u64), column: &str| match column {
                "size" => Some(SortKey::Number(item.1 as f64)),
                _ => Some(SortKey::Text(item.0.clone())),
            },
        };

        let query = TableQuery {
            search: Some(" ITEM-2 ".into()),
            sort: Some("size".into()),
            direction: Some(Direction::Desc),
            page: 1,
        };
        let (rows, sort, pagination) = listing().query(&query, &["size"]);
        let sizes: Vec<u64> = rows.iter().map(|row| row.1).collect();
        assert_eq!(sizes, [29, 28, 27, 26, 25, 24, 23, 22, 21, 20, 2]);
        assert_eq!(sort.map(|sort| sort.column), Some("size".to_owned()));
        assert_eq!((pagination.total, pagination.last_page), (11, 1));

        // An unknown column leaves the order, and a page past the last shows the last
        let query = TableQuery {
            sort: Some("secret".into()),
            page: 9,
            ..TableQuery::default()
        };
        let (rows, sort, pagination) = listing().query(&query, &["size"]);
        assert_eq!(sort, None);
        assert_eq!((pagination.page, rows.len(), rows[0].1), (2, 5, 26));
    }
}
