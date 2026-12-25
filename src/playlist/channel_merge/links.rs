//! Plan the complete live chain before touching its rows. A NULL owner can
//! mean a manual link, an API write, a copied playlist or a pre-upgrade row.
use std::collections::{BTreeMap, HashMap, HashSet};

use laravel::db::{self, Values, col};
use laravel::stream::TryStreamExt;
use laravel::time::Timestamp;

use super::{Channel, Merge};
use crate::models::ChannelFailover;
use crate::support::app_time;

/// Changes to one playlist's links. The caller locks the rows and applies
/// these changes in the same transaction as the channel updates.
#[derive(Default)]
pub(crate) struct Changes {
    remove: Vec<i64>,
    reorder: Vec<(i64, i32)>,
    insert: Vec<(i64, i64, i32)>,
}

impl Changes {
    pub(crate) fn plan(
        existing: &[ChannelFailover],
        desired: &mut BTreeMap<i64, Vec<i64>>,
        owner: Option<i64>,
        prune: bool,
    ) -> laravel::Result<Self> {
        let mut changes = Self::default();
        let mut retained = HashMap::new();
        let mut reserved = HashMap::<i64, HashSet<i32>>::new();
        for row in existing {
            let key = (row.channel_id, row.channel_failover_id);
            let managed = owner.is_some() && row.auto_merge_playlist_id == owner;
            let wanted = desired.get(&key.0).is_some_and(|ids| ids.contains(&key.1));
            if managed && prune && !wanted {
                changes.remove.push(row.id);
                continue;
            }
            if !managed || !wanted {
                reserved.entry(key.0).or_default().insert(row.sort.unwrap_or(i32::MAX));
            }
            if !wanted {
                // Do not promote a backup over a protected link pointing to it.
                if desired.get(&key.1).is_some_and(|ids| ids.contains(&key.0)) {
                    return Err(laravel::Error::msg(
                        "A protected failover conflicts with the selected primary.",
                    ));
                }
                continue;
            }
            if retained.insert(key, (row, managed)).is_some() {
                return Err(laravel::Error::msg("Duplicate live failover links need review."));
            }
        }

        for (&master, backups) in desired {
            let mut next = 1;
            let mut order = HashMap::new();
            for &backup in backups.iter() {
                let current = retained.get(&(master, backup));
                if let Some((row, false)) = current {
                    order.insert(backup, (row.sort.unwrap_or(i32::MAX), row.id));
                    continue;
                }
                while reserved.get(&master).is_some_and(|sorts| sorts.contains(&next)) {
                    next += 1;
                }
                match current {
                    Some((row, _)) if row.sort != Some(next) => changes.reorder.push((row.id, next)),
                    None => changes.insert.push((master, backup, next)),
                    _ => {}
                }
                order.insert(backup, (next, 0));
                next += 1;
            }
            // A preview must return the actual order after honoring manual positions.
            backups.sort_by_key(|id| order[id]);
        }
        Ok(changes)
    }

    pub(crate) fn changed(&self) -> bool {
        !(self.remove.is_empty() && self.reorder.is_empty() && self.insert.is_empty())
    }

    pub(crate) async fn apply(&self, user: i64, owner: Option<i64>, now: Timestamp) -> laravel::Result<()> {
        if let Some(playlist) = owner {
            let owned = || {
                db::table("channel_failovers")
                    .filter(col("user_id").eq(user) & col("auto_merge_playlist_id").eq(playlist))
            };
            for ids in self.remove.chunks(1000) {
                owned().filter(col("id").is_in(ids.iter().copied())).delete().await?;
            }
            for &(id, sort) in &self.reorder {
                owned()
                    .filter(col("id").eq(id))
                    .update(Values::new().set("sort", sort).set("updated_at", now))
                    .await?;
            }
        }
        for rows in self.insert.chunks(500) {
            let values: Vec<_> = rows
                .iter()
                .map(|&(master, backup, sort)| {
                    Values::new()
                        .set("user_id", user)
                        .set("channel_id", master)
                        .set("channel_failover_id", backup)
                        .set("auto_merge_playlist_id", owner)
                        .set("sort", sort)
                        .set("created_at", now)
                        .set("updated_at", now)
                })
                .collect();
            db::table("channel_failovers").insert(values).await?;
        }
        Ok(())
    }
}

/// Resolve all stream ID, fallback-name and regex groups before pruning. No
/// database transaction is held open while ranking or probing a stream.
#[derive(Default)]
pub(super) struct LivePlan {
    pub(super) desired: BTreeMap<i64, Vec<i64>>,
    pub(super) unresolved: HashSet<i64>,
    observed: HashMap<i64, Input>,
}

#[derive(PartialEq)]
struct Input {
    playlist: Option<i64>,
    group: Option<i64>,
    stream: String,
    enabled: bool,
    healthy: Option<bool>,
}

impl From<&Channel> for Input {
    fn from(channel: &Channel) -> Self {
        Self {
            playlist: channel.playlist_id,
            group: channel.group_id,
            stream: super::first_filled(&channel.stream_id_custom, &channel.stream_id),
            enabled: channel.enabled,
            healthy: channel.last_scrubber_live,
        }
    }
}

impl LivePlan {
    pub(super) fn observe(&mut self, channel: &Channel) {
        self.observed.entry(channel.id).or_insert_with(|| Input::from(channel));
    }
}

impl Merge<'_> {
    pub(super) async fn apply_live(&mut self) -> laravel::Result<()> {
        let owner = self.options.auto_merge_playlist_id;
        let user = self.options.user_id;
        let prune = self.full_live_rebuild();
        let now = app_time::now(&self.timezone);
        db::transaction(async |_| {
            if let Some(id) = owner {
                // Serialize rebuilds even when the first run has no links to lock.
                crate::models::Playlist::query()
                    .filter(col("id").eq(id) & col("user_id").eq(user))
                    .lock_for_update()
                    .first()
                    .await?
                    .ok_or_else(|| laravel::Error::msg("Automatic merge playlist unavailable."))?;
            }
            let mut existing = Vec::new();
            let mut pages = self.owned_failovers_query().lock_for_update().chunk_by_id(500);
            while let Some(page) = pages.try_next().await? {
                for mut row in page {
                    if !self.live.observed.contains_key(&row.channel_id) {
                        continue;
                    }
                    // Reserve positions even when only part of a chain was
                    // evaluated. Mask ownership for this plan only.
                    if !self.live.observed.contains_key(&row.channel_failover_id)
                        || self.live.unresolved.contains(&row.channel_id)
                        || self.live.unresolved.contains(&row.channel_failover_id)
                    {
                        row.auto_merge_playlist_id = None;
                    }
                    existing.push(row);
                }
            }
            let mut touched = self.enabled.keys().copied().collect::<Vec<_>>();
            for link in &existing {
                touched.push(link.channel_id);
                if self.live.observed.contains_key(&link.channel_failover_id) {
                    touched.push(link.channel_failover_id);
                }
            }
            for (master, backups) in &self.live.desired {
                touched.push(*master);
                touched.extend(backups);
            }
            touched.sort_unstable();
            touched.dedup();
            for ids in touched.chunks(500) {
                let channels = self
                    .channels()
                    .filter(col("id").is_in(ids.iter().copied()))
                    .order_by(col("id").asc())
                    .lock_for_update()
                    .get()
                    .await?;
                if channels.len() != ids.len()
                    || channels.into_iter().any(|model| {
                        let current = Channel::from_model(model, false, false);
                        self.live.observed.get(&current.id) != Some(&Input::from(&current))
                    })
                {
                    return Err(laravel::Error::msg(
                        "Live channels changed during the merge. Retry the merge.",
                    ));
                }
            }
            let changes = Changes::plan(&existing, &mut self.live.desired, owner, prune)?;
            if changes.changed() {
                changes.apply(user, owner, now).await?;
            }
            for (&id, &enabled) in &self.enabled {
                self.channels()
                    .filter(col("id").eq(id))
                    .update_values(Values::new().set("enabled", enabled).set("updated_at", now))
                    .await?;
            }
            self.counts.enabled_changed = !self.enabled.is_empty();
            Ok(())
        })
        .await
    }
}
