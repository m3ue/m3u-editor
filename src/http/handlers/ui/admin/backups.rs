//! Backup & Restore (the Filament Spatie backup plugin's page, `App\Filament\Pages\Backups`):
//! the archives on the backup disks, and creating, uploading, restoring, downloading and
//! deleting them. Admins only.

use laravel::auth::{Authenticated, policy};
use laravel::http::{File, UploadedFile};
use laravel::prelude::*;
use laravel_rust_wayfinder::Page;

use crate::backup::{self, Entry};
use crate::http::handlers::ui::resource::{
    Action, Column, Field, Icon, Listing, Row, SortKey, Table, TableQuery, Variant, toast,
};
use crate::jobs::{CreateBackup, RestoreBackup};
use crate::models::User;
use crate::support::settings::GeneralSettings;
use crate::support::{lang, numbers};

/// `Backups::canAccess()` and the `download-backup` and `delete-backup` gates.
pub struct BackupPolicy;

#[policy]
impl BackupPolicy {
    pub fn manage(user: &User) -> bool {
        user.is_admin
    }
}

/// The page's columns that sort.
const SORTABLE: &[&str] = &["path", "date"];

/// The backups.
#[derive(Page)]
#[page("backups/Index")]
pub struct Index {
    table: Table,
}

pub async fn index(
    user: Authenticated<User>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    user.authorize(BackupPolicy::manage, ()).await?;

    let entries = backup::list().await?;
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    let format_date = |entry: &Entry| {
        crate::support::php_date_format::format(&entry.date.to_zoned_datetime(timezone.clone()), &date_format)
    };

    let choices: Vec<(String, String)> = entries
        .iter()
        .map(|entry| (entry.path.clone(), entry.path.clone()))
        .collect();
    let searchable: Vec<(Entry, String)> = entries
        .into_iter()
        .map(|entry| {
            let date = format_date(&entry);
            (entry, date)
        })
        .collect();
    let (page, sort, pagination) = Listing {
        items: searchable,
        // The path, disk and date, as the plugin's search reads them
        searchable: |(entry, date): &(Entry, String)| format!("{}{}{}", entry.path, entry.disk, date),
        sort_key: |(entry, _): &(Entry, String), column: &str| match column {
            "path" => Some(SortKey::Text(entry.path.clone())),
            "date" => Some(SortKey::Number(entry.date.as_second() as f64)),
            _ => None,
        },
    }
    .query(&query, SORTABLE);

    let rows = page
        .into_iter()
        .map(|(entry, date)| {
            Row::new(key(&entry.disk, &entry.path))
                .cell("path", entry.path)
                .cell("date", date)
                .cell("size", human_readable_size(entry.size))
                .actions(&["download", "delete"])
        })
        .collect();

    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::code("path", "Path").sortable(),
            Column::text("date", "Date").sortable(),
            Column::badge("size", "Size"),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::post("restore", "Restore Backup", "/backups/restore")
                .icon(Icon::ArchiveRestore)
                .confirm(
                    "Restore Backup",
                    Some("NOTE: Only the database will be restored, which will overwrite any existing data with the backup data. Files will not be automatically restored, you will need to manually re-upload them where needed."),
                    "Restore now",
                )
                .field(
                    Field::select("backup", "Backup file", choices)
                        .help("Select the backup you would like to restore.")
                        ,
                )
                .rules_from::<RestoredBackup>(),
            Action::post("upload", "Upload Backup", "/backups/upload")
                .icon(Icon::Upload)
                .confirm(
                    "Upload Backup",
                    Some("NOTE: Only properly formatted backups will be accepted. If the backup is not valid, you will receive an error when attempting to restore."),
                    "Upload now",
                )
                .field(
                    Field::file("backup", "Backup file (.ZIP files only)", &[".zip", "application/zip"])
                        .help("Select the backup file you would like to upload.")
                        ,
                )
                .rules_from::<UploadedBackup>(),
            Action::post("create", "Create Backup", "/backups")
                .icon(Icon::DatabaseBackup)
                .variant(Variant::Default)
                .confirm(
                    "Create Backup",
                    Some("NOTE: When restoring a backup, only the database will be restored, files will not be automatically restored. You will need to manually re-upload them where needed."),
                    "Create now",
                )
                .field(
                    Field::toggle("include_files", "Include Files")
                        .help("When enabled, the backup will include your uploaded Playlist and EPG files."),
                ),
        ],
        row_actions: vec![
            Action::link("download", "Download", "/backups/{key}/download")
                .icon(Icon::Download)
                .icon_only(),
            Action::delete("delete", "Delete", "/backups/{key}")
                .icon_only()
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Confirm"),
        ],
        bulk_actions: vec![
            Action::delete("delete", "Delete selected", "/backups")
                .confirm("Delete selected", Some("Delete the selected backup(s) now?"), "Yes, delete now"),
        ],
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: "No backups".to_owned(),
    };
    Ok(Index { table }.render())
}

#[laravel::input]
#[validate(authorize(BackupPolicy::manage))]
pub struct NewBackup {
    #[serde(default)]
    include_files: bool,
}

/// Create Backup.
pub async fn store(Valid(input): Valid<NewBackup>) -> laravel::Result<Redirect> {
    CreateBackup {
        include_files: input.include_files,
        prune: None,
    }
    .dispatch()
    .await?;
    toast(
        "success",
        "Backup is being created",
        Some(
            "Backup is being created in the background. Depending on the size of your database and files, this could take a while.",
        ),
    )?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(authorize(BackupPolicy::manage))]
pub struct UploadedBackup {
    /// Livewire's upload limit (`max:1024000`, in kilobytes).
    #[validate(required, extensions("zip"), max_kilobytes(1_024_000))]
    backup: UploadedFile,
}

/// Upload Backup: kept under its own name (`preserveFilenames()`) with the other archives.
pub async fn upload(Valid(input): Valid<UploadedBackup>) -> laravel::Result<Redirect> {
    let Some(name) = upload_name(input.backup.client_name()) else {
        laravel::validation::invalid!(backup => lang::get("The backup file name may only contain letters, numbers, dashes, underscores, spaces and dots."));
    };
    input.backup.store_as(backup::NAME, name).disk(backup::DISKS[0]).await?;
    toast(
        "success",
        "Backup has been uploaded",
        Some("Backup file has been uploaded, you can now restore it if needed."),
    )?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(authorize(BackupPolicy::manage))]
pub struct RestoredBackup {
    #[validate(required)]
    backup: String,
}

/// Restore Backup.
pub async fn restore(Valid(input): Valid<RestoredBackup>) -> laravel::Result<Redirect> {
    if !backup::list().await?.iter().any(|entry| entry.path == input.backup) {
        laravel::validation::invalid!(backup => lang::get("The selected backup file is invalid."));
    }
    RestoreBackup { path: input.backup }.dispatch().await?;
    toast(
        "success",
        "Backup is being restored",
        Some(
            "Backup is being restored in the background. Depending on the size of the backup, this could take a while.",
        ),
    )?;
    Ok(Redirect::back())
}

/// `BackupDownloadController`: the archive streamed (with range requests) under its own name.
pub async fn download(
    user: Authenticated<User>,
    Params((disk, path)): Params<(String, String)>,
) -> laravel::Result<File> {
    user.authorize(BackupPolicy::manage, ()).await?;
    let entry = find(&disk, &path).await?.or_abort(404)?;
    let file = crate::support::storage::local_disk().join(&entry.path);
    let name = entry.path.rsplit('/').next().unwrap_or(&entry.path).to_owned();
    Ok(File::download(file).name(name))
}

/// Delete one backup.
pub async fn destroy(
    user: Authenticated<User>,
    Params((disk, path)): Params<(String, String)>,
) -> laravel::Result<Redirect> {
    user.authorize(BackupPolicy::manage, ()).await?;
    let entry = find(&disk, &path).await?.or_abort(404)?;
    backup::delete(&entry.disk, &entry.path).await?;
    toast("success", "Backup deleted successfully.", None)?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(authorize(BackupPolicy::manage))]
pub struct SelectedBackups {
    #[validate(required)]
    keys: Vec<String>,
}

/// Delete the selected backups.
pub async fn destroy_selected(Valid(input): Valid<SelectedBackups>) -> laravel::Result<Redirect> {
    for key in &input.keys {
        if let Some((disk, path)) = key.split_once('/')
            && let Some(entry) = find(disk, path).await?
        {
            backup::delete(&entry.disk, &entry.path).await?;
        }
    }
    toast("success", "Selected backups deleted successfully", None)?;
    Ok(Redirect::back())
}

/// A backup's row key: its disk and path (base64url, as the PHP download route took it), so
/// it fits in one path segment each.
fn key(disk: &str, path: &str) -> String {
    let encoded = crate::support::hash::base64_encode(path.as_bytes());
    format!(
        "{disk}/{}",
        encoded.replace('+', "-").replace('/', "_").trim_end_matches('=')
    )
}

/// The listed backup a key names. Only the list's own archives are reachable, so a key can't
/// name another file.
async fn find(disk: &str, encoded: &str) -> laravel::Result<Option<Entry>> {
    let standard = encoded.replace('-', "+").replace('_', "/");
    let Ok(path) = String::from_utf8(crate::support::hash::base64_decode(&standard)) else {
        return Ok(None);
    };
    Ok(backup::list()
        .await?
        .into_iter()
        .find(|entry| entry.disk == disk && entry.path == path))
}

/// The uploaded archive's file name: the browser's, when it's a plain name.
fn upload_name(client_name: &str) -> Option<String> {
    let name = client_name.rsplit(['/', '\\']).next()?.trim();
    let plain = !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || matches!(char, '-' | '_' | '.' | ' '));
    plain.then(|| name.to_owned())
}

/// spatie/laravel-backup's `Format::humanReadableSize()`.
fn human_readable_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes == 0 {
        return format!("0 {}", UNITS[1]);
    }
    let mut size = bytes as f64;
    let mut unit = 0;
    while size > 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    format!("{} {}", numbers::float_to_string(numbers::round(size, 2)), UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::{human_readable_size, upload_name};

    #[test]
    fn sizes_read_like_spatie_backups() {
        assert_eq!(human_readable_size(0), "0 KB");
        assert_eq!(human_readable_size(1024), "1024 B");
        assert_eq!(human_readable_size(1536), "1.5 KB");
        assert_eq!(human_readable_size(5 * 1024 * 1024 + 1), "5 MB");
    }

    #[test]
    fn keeps_only_plain_upload_names() {
        assert_eq!(
            upload_name("2026-01-01-00-00-00.zip").as_deref(),
            Some("2026-01-01-00-00-00.zip")
        );
        assert_eq!(
            upload_name("C:\\Users\\me\\my backup.zip").as_deref(),
            Some("my backup.zip")
        );
        assert_eq!(upload_name("../../etc/passwd.zip").as_deref(), Some("passwd.zip"));
        assert_eq!(upload_name(".hidden.zip"), None);
        assert_eq!(upload_name("bad;name.zip"), None);
    }
}
