use laravel::time::{SignedDuration, Timestamp};

/// `PruneOldBackups`: past the newest `max` archives, and those older than
/// `delete_after_days`, are deleted (either limit off at 0). It runs after the replacement
/// backup, which reports a failure without failing, so with `require_backup_since` nothing is
/// pruned unless an archive from that point on exists: repeated failures can't age out every
/// archive.
pub async fn prune(max: i64, delete_after_days: i64, require_backup_since: Option<Timestamp>) -> laravel::Result<()> {
    if max <= 0 && delete_after_days <= 0 {
        return Ok(());
    }
    let entries = super::list().await?;

    if let Some(since) = require_backup_since {
        // `startOfSecond()`
        let since =
            Timestamp::from_second(since.as_second()).map_err(|error| laravel::Error::msg(error.to_string()))?;
        if !entries.iter().any(|entry| entry.date >= since) {
            tracing::warn!("Skipping backup pruning: no new backup was created, keeping the existing ones.");
            return Ok(());
        }
    }

    let mut doomed = Vec::new();
    if max > 0 && entries.len() as i64 > max {
        doomed.extend(entries.iter().skip(max as usize));
    }
    if delete_after_days > 0 {
        let cutoff = laravel::now()
            .timestamp()
            .checked_sub(SignedDuration::from_hours(24 * delete_after_days))
            .map_err(|error| laravel::Error::msg(error.to_string()))?;
        for entry in entries.iter().filter(|entry| entry.date < cutoff) {
            if !doomed.iter().any(|doomed| doomed.path == entry.path) {
                doomed.push(entry);
            }
        }
    }

    for entry in doomed {
        tracing::info!("Deleting old backup: {}", entry.path);
        laravel::storage::disk(&entry.disk)?.delete(&entry.path).await?;
    }
    Ok(())
}
