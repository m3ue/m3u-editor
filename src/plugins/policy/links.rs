//! One locked service, never a playlist-wide cleanup. Keep unrelated historical
//! links between backups and reserve manual positions in the playable chain.
use std::collections::{HashMap, HashSet};

use laravel::db::col;

use super::{Plan, Selection};
use crate::models::{Channel, ChannelFailover};
use crate::playlist::channel_merge::LinkWriter;

#[derive(Default)]
pub(super) struct Changes {
    remove: Vec<i64>,
    save: Vec<(i64, i64)>,
}

impl Changes {
    pub(super) fn plan(
        selection: &Selection,
        channels: &[Channel],
        links: &[ChannelFailover],
        primary: i64,
        backups: &mut [i64],
    ) -> laravel::Result<Self> {
        let mut changes = Self::default();
        let mut current = HashMap::new();
        let mut reserved = HashSet::new();
        let mut order = HashMap::new();

        for link in links {
            let from = link.channel_id;
            let to = link.channel_failover_id;
            let owned = link.auto_merge_playlist_id == Some(selection.playlist_id);
            let protected = link.regex_matched || link.metadata.is_some() || (!owned && !link.can_adopt());
            if from == primary && backups.contains(&to) {
                if current.insert(to, link).is_some() {
                    return Err(laravel::Error::msg("Duplicate failovers need review."));
                }
                if protected {
                    let sort = link.sort.unwrap_or(i32::MAX);
                    reserved.insert(sort);
                    order.insert(to, (sort, link.id));
                }
                continue;
            }

            // As in prepare_master, a promoted feed stops being a backup. Only
            // reverse an unclaimed old link when both feeds already belonged
            // to this exact service. A plugin cannot infer that from a number.
            let promotion = to == primary && backups.contains(&from);
            if !protected && (owned || (promotion && same_service(selection, channels, from, to))) {
                changes.remove.push(link.id);
            } else if from == primary || to == primary || selection.hold.contains(&from) || selection.hold.contains(&to)
            {
                return Err(laravel::Error::msg("Selection conflicts with a protected failover."));
            }
        }

        let mut next = 1;
        for &id in backups.iter() {
            if order.contains_key(&id) {
                continue;
            }
            while reserved.contains(&next) {
                next += 1;
            }
            if current
                .get(&id)
                .is_none_or(|link| link.sort != Some(next) || link.can_adopt())
            {
                changes.save.push((id, i64::from(next)));
            }
            order.insert(id, (next, 0));
            next += 1;
        }
        backups.sort_by_key(|id| order[id]);
        Ok(changes)
    }

    pub(super) fn changed(&self) -> bool {
        !self.remove.is_empty() || !self.save.is_empty()
    }

    pub(super) async fn apply(&self, plan: &Plan, playlist: i64) -> laravel::Result<()> {
        if !self.remove.is_empty() {
            ChannelFailover::query()
                .filter(ChannelFailover::user_id.eq(plan.owner))
                .filter(ChannelFailover::id.is_in(self.remove.iter().copied()))
                .filter(
                    ChannelFailover::auto_merge_playlist_id.eq(playlist)
                        | (ChannelFailover::origin_unknown.eq(true)
                            & ChannelFailover::auto_merge_playlist_id.is_null()),
                )
                .filter(col("metadata").is_null() & ChannelFailover::regex_matched.eq(false))
                .delete()
                .await?;
        }
        let writer = LinkWriter {
            user_id: plan.owner,
            auto_merge_playlist_id: Some(playlist),
            now: plan.now,
        };
        for &(backup, position) in &self.save {
            writer.save(plan.primary, backup, position, false).await?;
        }
        Ok(())
    }
}

fn same_service(selection: &Selection, channels: &[Channel], from: i64, to: i64) -> bool {
    [from, to].into_iter().all(|id| {
        channels
            .iter()
            .any(|channel| channel.id == id && channel.stream_id_custom.as_deref() == Some(&selection.stream_id))
    })
}
