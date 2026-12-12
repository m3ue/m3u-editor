//! Assets (`AssetResource`): the cached logos, uploads and placeholder images, indexed by
//! `crate::media::assets` each time the page opens, with their stats, preview and delete, and
//! uploading, rescanning and the logo repository's actions.

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::http::{HeaderValue, UploadedFile, header};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;
use serde_json::json;

use crate::http::handlers::ui::resource::list::Selected;
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Icon, Row, Table, TableFilter, Tone, Variant, toast,
};
use crate::media::assets;
use crate::models::{Asset, User};
use crate::support::numbers::{float_to_string, number_format, round};
use crate::support::settings::GeneralSettings;
use crate::support::{lang, php_date_format};

/// The columns the search box reads.
const SEARCHABLE: &[&str] = &["name", "path", "mime_type"];

/// The columns that sort.
const SORTABLE: &[&str] = &["name", "source", "disk", "extension", "size_bytes", "last_modified_at"];

/// The assets.
#[derive(Page)]
#[page("assets/Index")]
pub struct Index {
    stats: Vec<Stat>,
    table: Table,
}

/// One of `AssetStatsOverview`'s cards.
#[typescript]
#[derive(Serialize)]
pub struct Stat {
    label: String,
    value: String,
    description: String,
    icon: Icon,
}

/// `canAccess()`: admins and users who may use the tools.
fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.has_permission("use_tools"), 403)
}

/// The table's query, with its filters.
#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct AssetQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    source: Option<String>,
    disk: Option<String>,
    is_image: Option<String>,
}

impl AssetQuery {
    fn table(&self) -> resource::TableQuery {
        resource::TableQuery {
            search: self.search.clone(),
            sort: self.sort.clone(),
            direction: self.direction,
            page: self.page,
        }
    }

    /// A visit with nothing picked: the page opening (Filament's `mount()`), not paging.
    fn is_fresh(&self) -> bool {
        self.search.is_none()
            && self.sort.is_none()
            && self.page <= 1
            && self.source.is_none()
            && self.disk.is_none()
            && self.is_image.is_none()
    }
}

/// The `formatBytes()` of the stats widget.
fn format_bytes(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes <= 0 {
        return "0 B".to_owned();
    }
    let power = ((bytes as f64).ln() / 1024f64.ln()).floor().clamp(0.0, 4.0) as i32;
    format!(
        "{} {}",
        float_to_string(round(bytes as f64 / 1024f64.powi(power), 2)),
        UNITS[power as usize]
    )
}

/// The size column (`number_format($state / 1024, 2).' KB'`).
fn size_label(bytes: Option<i64>) -> String {
    match bytes {
        Some(bytes) if bytes != 0 => format!("{} KB", number_format(bytes as f64 / 1024.0, 2)),
        _ => "-".to_owned(),
    }
}

#[derive(db::FromRow)]
struct SourceTotals {
    source: String,
    count: i64,
    total_bytes: i64,
}

/// `AssetStatsOverview::getStats()`.
async fn stats() -> laravel::Result<Vec<Stat>> {
    // `SUM()` of a bigint is numeric in Postgres: cast back so it reads as an integer
    let totals: Vec<SourceTotals> = db::table("assets")
        .group_by(["source"])
        .select(["source"])
        .add_select([
            col("id").count().alias("count"),
            db::raw!("COALESCE(SUM(size_bytes), 0)::bigint").alias("total_bytes"),
        ])
        .get()
        .await?;
    let images = Asset::query().filter(Asset::is_image.eq(true)).count().await? as i64;
    let total = |source: Option<&str>| {
        totals
            .iter()
            .filter(|row| source.is_none_or(|source| row.source == source))
            .fold((0, 0), |(count, bytes), row| {
                (count + row.count, bytes + row.total_bytes)
            })
    };
    let (count, bytes) = total(None);
    let (uploads, upload_bytes) = total(Some("upload"));
    let (cached, cached_bytes) = total(Some("logo_cache"));
    let size_total = |bytes| lang::trans(":size total size", &[("size", &format_bytes(bytes))]);
    Ok(vec![
        Stat {
            label: lang::get("Total Assets"),
            value: number_format(count as f64, 0),
            description: lang::trans(":images images", &[("images", &number_format(images as f64, 0))]),
            icon: Icon::Image,
        },
        Stat {
            label: lang::get("Total Storage"),
            value: format_bytes(bytes),
            description: lang::trans(
                ":uploaded uploaded · :cached cached",
                &[
                    ("uploaded", &format_bytes(upload_bytes)),
                    ("cached", &format_bytes(cached_bytes)),
                ],
            ),
            icon: Icon::HardDrive,
        },
        Stat {
            label: lang::get("Uploaded"),
            value: number_format(uploads as f64, 0),
            description: size_total(upload_bytes),
            icon: Icon::Upload,
        },
        Stat {
            label: lang::get("Cached Logos"),
            value: number_format(cached as f64, 0),
            description: size_total(cached_bytes),
            icon: Icon::Bookmark,
        },
    ])
}

/// The asset's preview dialog (`filament.assets.preview`): the image, its details and a cached
/// logo's metadata.
async fn preview_action(asset: &Asset, modified: &str) -> Action {
    let metadata = assets::metadata_for(asset).await;
    let metadata = match metadata {
        Some(metadata) if !metadata.is_empty() => {
            Field::callout("metadata", Some("Metadata"), String::new(), Tone::Gray)
                .callout_code(serde_json::to_string_pretty(&metadata).unwrap_or_default())
        }
        _ => Field::display("metadata", "Metadata", lang::get("No metadata found for this asset.")),
    };
    Action::post("preview", "Preview", "")
        .icon(Icon::Eye)
        .icon_only()
        .view_only()
        .confirm(&asset.name, None, "Close")
        .field(Field::image(
            "image",
            "Preview",
            asset.is_image.then(|| format!("/assets/{}/preview", asset.id)),
            "Preview is only available for image assets.",
        ))
        .field(Field::display("source", "Source", asset.source.clone()))
        .field(Field::display("disk", "Disk", asset.disk.clone()))
        .field(Field::display("path", "Path", asset.path.clone()))
        .field(Field::display(
            "mime_type",
            "MIME Type",
            asset.mime_type.clone().unwrap_or_else(|| "-".to_owned()),
        ))
        .field(Field::display("size", "Size", size_label(asset.size_bytes)))
        .field(Field::display("modified", "Modified", modified.to_owned()))
        .field(metadata)
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<AssetQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let settings = GeneralSettings::load().await?;
    if query.is_fresh() {
        assets::sync(&settings.timezone()).await?;
    }
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    let formatted = |at: Option<Timestamp>| {
        at.map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), &date_format))
    };

    let sources = vec![
        Choice::new("logo_cache", "Logo Cache"),
        Choice::new("upload", "Uploads"),
        Choice::new("placeholder", "Placeholders"),
    ];
    let disks = vec![Choice::new("local", "local"), Choice::new("public", "public")];
    let images = vec![Choice::new("1", "Yes"), Choice::new("0", "No")];
    let filters = vec![
        TableFilter::new("source", "Source", sources, query.source.clone()),
        TableFilter::new("disk", "Disk", disks, query.disk.clone()),
        TableFilter::new("is_image", "Images only", images, query.is_image.clone()),
    ];

    let mut builder = Asset::query().order_by(col("last_modified_at").desc());
    if let Some(source) = filters[0].value.clone() {
        builder = builder.filter(Asset::source.eq(source));
    }
    if let Some(disk) = filters[1].value.clone() {
        builder = builder.filter(Asset::disk.eq(disk));
    }
    if let Some(images) = filters[2].value.as_deref() {
        builder = builder.filter(Asset::is_image.eq(images == "1"));
    }
    let table_query = query.table();
    let (records, sort, pagination) = resource::paginate(builder, &table_query, SEARCHABLE, SORTABLE, "id").await?;
    let mut rows = Vec::new();
    for asset in records {
        let modified = formatted(asset.last_modified_at).unwrap_or_default();
        let preview = asset.is_image.then(|| format!("/assets/{}/preview", asset.id));
        let preview_action = preview_action(&asset, &modified).await;
        rows.push(
            Row::new(asset.id.to_string())
                .action(preview_action)
                .cell(
                    "preview",
                    json!(preview.unwrap_or_else(|| "/placeholder.png".to_owned())),
                )
                .cell("is_image", asset.is_image)
                .cell("name", asset.name)
                .cell("source", asset.source)
                .cell("disk", asset.disk)
                .cell("path", asset.path)
                .cell("mime_type", json!(asset.mime_type))
                .cell("extension", json!(asset.extension))
                .cell("size_bytes", size_label(asset.size_bytes))
                .cell("last_modified_at", modified)
                .actions(&["preview", "delete"]),
        );
    }

    let repository = settings.bool("logo_repository_enabled", true);
    let mut menu = vec![Action::post("rescan", "Rescan storage", "/assets/rescan").icon(Icon::RefreshCw)];
    if repository {
        menu.push(
            Action::post(
                "refresh_repository",
                "Refresh Logo Repository",
                "/assets/refresh-logo-repository",
            )
            .icon(Icon::RotateCcw),
        );
        menu.push(Action::link("open_repository", "View Logo Repository", "/logo-repository").icon(Icon::Eye));
    }
    menu.push(
        Action::delete("clear_logo_cache", "Clear all cached logos", "/assets/logo-cache").confirm(
            "Clear all cached logos",
            Some("Are you sure you would like to do this?"),
            "Confirm",
        ),
    );

    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::image("preview", "Preview"),
            Column::boolean("is_image", "Img").toggleable().hidden(),
            Column::text("name", "Name").sortable(),
            Column::badge("source", "Source").sortable(),
            Column::badge("disk", "Disk").sortable(),
            Column::text("path", "Path").toggleable().hidden(),
            Column::text("mime_type", "Mime type").toggleable(),
            Column::text("extension", "Extension").sortable().toggleable(),
            Column::text("size_bytes", "Size").sortable(),
            Column::text("last_modified_at", "Modified").sortable(),
        ],
        rows,
        search: table_query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::post("upload", "Upload Asset", "/assets")
                .icon(Icon::Upload)
                .variant(Variant::Default)
                .confirm("Upload Asset", None, "Submit")
                .field(Field::file("file", "Asset file", &assets::SAFE_IMAGE_MIME_TYPES).required()),
            Action::group("actions", "Actions", menu),
        ],
        row_actions: vec![
            Action::post("preview", "Preview", "").icon(Icon::Eye).icon_only(),
            Action::delete("delete", "Delete", "/assets/{key}").icon_only().confirm(
                "Delete",
                Some("Are you sure you would like to do this?"),
                "Confirm",
            ),
        ],
        bulk_actions: vec![Action::delete("delete", "Delete selected files", "/assets").confirm(
            "Delete selected files",
            Some("Are you sure you would like to do this?"),
            "Confirm",
        )],
        record_action: Some("preview".to_owned()),
        poll: None,
        filters,
        empty: "No assets".to_owned(),
    };
    Ok(Index {
        stats: stats().await?,
        table,
    }
    .render())
}

#[laravel::input]
#[validate(anyone)]
pub struct Upload {
    #[validate(
        required,
        mimes("jpg", "jpeg", "png", "gif", "webp", "bmp", "ico"),
        extensions("jpg", "jpeg", "png", "gif", "webp", "bmp", "ico"),
        label = "Asset file"
    )]
    file: Option<UploadedFile>,
}

/// "Upload Asset": stored under its own name (`preserveFilenames()`) and indexed.
pub async fn store(Authenticated(user): Authenticated<User>, Valid(input): Valid<Upload>) -> laravel::Result<Redirect> {
    access(&user)?;
    let Some(file) = input.file else {
        laravel::validation::invalid!(file => lang::trans("validation.required", &[("attribute", &lang::get("Asset file"))]));
    };
    // Only the name: a client's name can't reach outside the folder
    let name = std::path::Path::new(file.client_name())
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty() && name != "." && name != "..")
        .unwrap_or_else(|| "upload".to_owned());
    let path = file.store_as(assets::UPLOAD_DIRECTORY, name).disk("public").await?;
    let timezone = GeneralSettings::load().await?.timezone();
    let asset = assets::index_file("public", &path, "upload", &timezone).await?;
    toast(
        "success",
        "Asset uploaded",
        Some(&lang::trans("Stored :name.", &[("name", &asset.name)])),
    )?;
    Ok(Redirect::back())
}

/// "Rescan storage".
pub async fn rescan(Authenticated(user): Authenticated<User>) -> laravel::Result<Redirect> {
    access(&user)?;
    let timezone = GeneralSettings::load().await?.timezone();
    let count = assets::sync(&timezone).await?;
    toast(
        "success",
        "Asset scan complete",
        Some(&lang::trans("Indexed :count files.", &[("count", &count.to_string())])),
    )?;
    Ok(Redirect::back())
}

/// "Refresh Logo Repository": its cached index dropped and built again.
pub async fn refresh_logo_repository(
    Authenticated(user): Authenticated<User>,
    request: Request,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let count = crate::http::handlers::images::refresh_logo_repository(&crate::http::root_url(&request)).await?;
    toast(
        "success",
        "Logo repository refreshed",
        Some(&lang::trans(
            "Indexed :count repository entries.",
            &[("count", &count.to_string())],
        )),
    )?;
    Ok(Redirect::back())
}

/// "Clear all cached logos".
pub async fn clear_logo_cache(Authenticated(user): Authenticated<User>) -> laravel::Result<Redirect> {
    access(&user)?;
    for asset in Asset::query().filter(Asset::source.eq("logo_cache")).get().await? {
        assets::delete_asset(asset).await?;
    }
    toast("success", "Cached logos removed", None)?;
    Ok(Redirect::back())
}

pub async fn destroy(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    access(&user)?;
    let asset = Asset::query().find(id).await?.or_abort(404)?;
    assets::delete_asset(asset).await?;
    toast("success", "Asset deleted", None)?;
    Ok(Redirect::back())
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    for asset in Asset::query().filter(Asset::id.is_in(ids)).get().await? {
        assets::delete_asset(asset).await?;
    }
    toast("success", "Selected assets deleted", None)?;
    Ok(Redirect::back())
}

/// `AssetPreviewController`: the file, for admins and users who may use the tools.
pub async fn preview(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Response> {
    access(&user)?;
    let asset = Asset::query().find(id).await?.or_abort(404)?;
    let bytes = assets::read(&asset).await.or_abort(404)?;
    let mut response = Response::new(bytes);
    let headers = response.headers_mut();
    let content_type = asset.mime_type.as_deref().unwrap_or("application/octet-stream");
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(content_type).unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=3600"));
    Ok(response)
}
