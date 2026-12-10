use spatie_backup::RunOptions;
use spatie_backup::commands::{BackupCommand, CommonOptions};

use crate::notifications::Notification;

/// `CreateBackup::handle()`: a backup of the database, and of the uploaded playlist and EPG
/// files when `include_files`. The admin hears how it went; a failure is reported, never
/// returned, since a backup also runs ahead of playlist syncs, which it must not stop.
/// Whether the backup was created.
pub async fn create(include_files: bool) -> laravel::Result<bool> {
    match run(include_files).await {
        Ok(Ok(())) => {
            if let Some(admin) = super::admin().await? {
                Notification::success()
                    .title("Backup created")
                    .body("Backup created successfully")
                    .send_to(admin)
                    .await?;
            }
            Ok(true)
        }
        // `backup:run` failed: what Spatie's `BackupHasFailed` listener (`BackupFailed`) says
        Ok(Err(error)) => {
            tracing::error!(error = %error, "Failed to create backup");
            if let Some(admin) = super::admin().await? {
                Notification::danger()
                    .title("Backup failed")
                    .body(format!("Backup failed, error: \"{error}\""))
                    .send_to(admin)
                    .await?;
            }
            Ok(false)
        }
        Err(error) => {
            tracing::error!(error = %error, "Failed to create backup");
            if let Some(admin) = super::admin().await? {
                let message = format!("Backup create failed: {error}");
                Notification::danger()
                    .title("Backup create failed")
                    .body("Backup create failed, please check the error logs for details")
                    .broadcast(admin)
                    .await;
                Notification::danger()
                    .title("Backup create failed")
                    .body(limit(&message, 500))
                    .send_to_database(admin)
                    .await?;
            }
            Ok(false)
        }
    }
}

/// `backup:run` (`--only-db` unless `include_files`): the outer error is the setup's (the
/// PostgreSQL client), the inner one the backup's.
async fn run(include_files: bool) -> laravel::Result<Result<(), spatie_backup::Error>> {
    let manager = super::manager(super::postgres::binary_path()?).await?;
    let command = BackupCommand::Run {
        options: RunOptions {
            only_db: !include_files,
            ..RunOptions::default()
        },
        common: CommonOptions::default(),
    };
    let now = std::time::SystemTime::try_from(laravel::now().timestamp())
        .map_err(|error| laravel::Error::msg(error.to_string()))?;
    Ok(manager.execute(&command, now.into()).await.map(|_| ()))
}

/// `Str::limit($value, $limit)`: cut to the width, with `...` when cut.
pub(super) fn limit(value: &str, width: usize) -> String {
    let cut = crate::support::strings::str_limit(value, width);
    if cut == value { cut } else { format!("{cut}...") }
}
