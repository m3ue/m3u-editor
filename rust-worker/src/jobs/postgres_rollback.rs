use laravel::queue::{Queueable, job};

use crate::models::User;
use crate::notifications::Notification;
use crate::support::lang;
use crate::support::php_cache::CacheLock;
use crate::support::system_health;

/// `DeletePostgresRollbackCopies`' `WithoutOverlapping('delete-postgres-rollback-copies')`,
/// without a release: a second click while a large copy is still going is dropped.
const OVERLAP_LOCK: &str =
    "laravel-queue-overlap:system.delete-postgres-rollback-copies:delete-postgres-rollback-copies";

/// `DeletePostgresRollbackCopies`: removes the PostgreSQL clusters `pg-cluster.sh` kept for
/// rollback after a major upgrade (System Health's "Delete PostgreSQL rollback copy"), then
/// tells the first admin.
/// `Str::limit($message, 500)`.
fn limit(message: &str) -> String {
    let limited = crate::support::strings::str_limit(message, 500);
    if limited == message {
        limited
    } else {
        format!("{limited}...")
    }
}

#[derive(Queueable)]
pub struct DeletePostgresRollbackCopies {}

#[job(name = "system.delete-postgres-rollback-copies", tries = 1, timeout = 60.minutes())]
impl DeletePostgresRollbackCopies {
    async fn handle(self) -> laravel::Result<()> {
        let Some(lock) = CacheLock::try_acquire(OVERLAP_LOCK, 3600).await else {
            return Ok(());
        };
        let deleted = system_health::delete_retained_copies().await;
        lock.release().await;

        let admin = User::query()
            .filter(User::is_admin.eq(true))
            .order_by(User::id.asc())
            .value(User::id)
            .await?;
        match deleted {
            Ok(()) => {
                if let Some(admin) = admin {
                    Notification::success()
                        .title(lang::get("PostgreSQL rollback copy deleted"))
                        .body(lang::get("PostgreSQL rollback copy deleted successfully"))
                        .send_to(admin)
                        .await?;
                }
            }
            Err(error) => {
                tracing::error!("Failed to delete PostgreSQL rollback copy: {error}");
                if let Some(admin) = admin {
                    let title = lang::get("Deleting PostgreSQL rollback copy failed");
                    Notification::danger()
                        .title(&title)
                        .body(lang::get("Please check the error logs for details"))
                        .broadcast(admin)
                        .await;
                    let message = lang::trans(
                        "Deleting the PostgreSQL rollback copy failed: :error",
                        &[("error", &error.to_string())],
                    );
                    Notification::danger()
                        .title(&title)
                        .body(limit(&message))
                        .send_to_database(admin)
                        .await?;
                }
            }
        }
        Ok(())
    }
}
