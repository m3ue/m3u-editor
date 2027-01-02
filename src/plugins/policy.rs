//! Preview and apply a single live service. The caller must name every affected
//! feed, including any backups that should be taken out of circulation.

mod links;

use std::collections::BTreeSet;

use laravel::db::{self, Values, col};
use laravel::numeric::Decimal;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::host::{Answer, Host};
use super::inventory::Activity;
use crate::models::{Channel, ChannelFailover, ExtensionPlugin, Group, Playlist};
use crate::playlist::channel_merge;
use crate::support::{app_time, settings::GeneralSettings};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    playlist_id: i64,
    candidates: Vec<i64>,
    #[serde(default)]
    hold: Vec<i64>,
    stream_id: String,
    channel: i32,
    group_id: Option<i64>,
}

impl Host {
    pub(super) async fn live_policy(&self, args: &Value, apply: bool) -> Answer {
        let owner = self.user()?;
        let selection: Selection =
            serde_json::from_value(args["selection"].clone()).map_err(|_| "Invalid live selection.")?;
        let ids: BTreeSet<_> = selection.candidates.iter().chain(&selection.hold).copied().collect();
        if selection.candidates.is_empty()
            || ids.len() > 100
            || ids.len() != selection.candidates.len() + selection.hold.len()
            || selection.channel < 1
            || selection.stream_id.trim().is_empty()
            || selection.stream_id.len() > 255
        {
            return Err("Expected a numbered live service and up to 100 distinct channels.".into());
        }
        let expected = if apply {
            Some(args["revision"].as_str().ok_or("Apply needs the preview revision.")?)
        } else {
            None
        };
        let plugin = ExtensionPlugin::query()
            .filter(ExtensionPlugin::plugin_id.eq(&self.plugin_id))
            .value(ExtensionPlugin::id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("Plugin not found.")?;
        let write = apply && !self.dry_run;
        db::transaction(async |_| reconcile(&selection, &ids, plugin, owner, expected, write).await)
            .await
            .map_err(|e| e.to_string())
    }
}

async fn reconcile(
    selection: &Selection,
    ids: &BTreeSet<i64>,
    plugin: i64,
    owner: i64,
    expected: Option<&str>,
    write: bool,
) -> laravel::Result<Value> {
    let playlist = Playlist::query()
        .filter(Playlist::id.eq(selection.playlist_id) & Playlist::user_id.eq(owner))
        .lock_for_update()
        .first()
        .await?
        .ok_or_else(|| laravel::Error::msg("Playlist not found."))?;
    ensure_idle(&playlist).await?;
    let channels = Channel::query()
        .filter(Channel::user_id.eq(owner) & Channel::playlist_id.eq(playlist.id))
        .filter(Channel::id.is_in(ids.iter().copied()) & Channel::is_vod.eq(false))
        .filter(Channel::is_aio_failover_clone.eq(false) & Channel::aio_integration_id.is_null())
        .order_by(Channel::id.asc())
        .lock_for_update()
        .get()
        .await?;
    if channels.len() != ids.len() {
        return Err(laravel::Error::msg("Expected live channels from this playlist."));
    }
    if let Some(group) = selection.group_id {
        Group::query()
            .filter(Group::id.eq(group) & Group::user_id.eq(owner) & Group::playlist_id.eq(playlist.id))
            .filter(Group::kind.eq("live") | Group::kind.is_null())
            .filter(Group::deleted_at.is_null() & Group::enabled.eq(true))
            .lock_for_update()
            .first()
            .await?
            .ok_or_else(|| laravel::Error::msg("Live group unavailable."))?;
    }
    let links = ChannelFailover::query()
        .filter(
            ChannelFailover::channel_id.is_in(ids.iter().copied())
                | ChannelFailover::channel_failover_id.is_in(ids.iter().copied()),
        )
        .order_by(ChannelFailover::sort.asc())
        .order_by(ChannelFailover::id.asc())
        .limit(101)
        .lock_for_update()
        .get()
        .await?;
    if links.len() > 100
        || links.iter().any(|link| {
            link.user_id != owner || !ids.contains(&link.channel_id) || !ids.contains(&link.channel_failover_id)
        })
    {
        return Err(laravel::Error::msg("Selection has links outside this service."));
    }
    let holds: Vec<(i64, i64, i64)> = db::table("extension_plugin_channel_holds")
        .filter(col("channel_id").is_in(ids.iter().copied()))
        .select(["channel_id", "extension_plugin_id", "user_id"])
        .order_by("channel_id")
        .lock_for_update()
        .get()
        .await?;
    let held: Vec<i64> = holds.iter().map(|row| row.0).collect();
    if holds.iter().any(|&(_, holder, user)| holder != plugin || user != owner)
        || channels.iter().any(|c| c.can_merge != Some(!held.contains(&c.id)))
    {
        return Err(laravel::Error::msg(
            "Merge eligibility was disabled outside this plugin.",
        ));
    }

    let timezone = GeneralSettings::load().await?.timezone();
    let mut candidates: Vec<_> = channels
        .iter()
        .filter(|c| selection.candidates.contains(&c.id))
        .cloned()
        .collect();
    // These feeds will share a slot. Clear their old slot order on the ranking
    // copies so a new or recovered feed with NULL sort cannot win a tie.
    // Native health, catch-up and quality still take precedence.
    for candidate in &mut candidates {
        candidate.sort = None;
        if let Some(group) = selection.group_id {
            candidate.group_id = Some(group);
        }
    }
    // Disabled backups can still own links from an earlier merge. Only the
    // enabled primary's chain is evidence of the current order on a tie.
    let incumbent = channels
        .iter()
        .filter(|channel| channel.enabled == Some(true))
        .min_by_key(|channel| (!links.iter().any(|link| link.channel_id == channel.id), channel.id))
        .map(|channel| channel.id);
    candidates.sort_by_key(|c| {
        (
            Some(c.id) != incumbent,
            links
                .iter()
                .position(|link| Some(link.channel_id) == incumbent && link.channel_failover_id == c.id)
                .unwrap_or(usize::MAX),
            c.enabled != Some(true),
            c.id,
        )
    });
    let (primary, mut backups) = channel_merge::rank_live(&playlist, candidates, &timezone).await?;
    let changes = links::Changes::plan(selection, &channels, &links, primary, &mut backups)?;
    let revision = hex::encode(Sha256::digest(
        serde_json::to_vec(&(
            plugin,
            owner,
            selection,
            &channels,
            &links,
            &held,
            &playlist.auto_merge_config,
            playlist.auto_merge_deactivate_failover,
            primary,
            &backups,
        ))
        .map_err(|_| laravel::Error::msg("Cannot snapshot live selection."))?,
    ));
    if expected.is_some_and(|old| old != revision) {
        return Err(laravel::Error::msg("Live selection changed. Preview again."));
    }

    let plan = Plan {
        plugin,
        owner,
        primary,
        backups,
        held,
        write,
        now: app_time::now(&timezone),
        deactivate: playlist.auto_merge_deactivate_failover,
    };
    let changed = plan.channels(selection, &channels).await?;
    let links_changed = changes.changed();
    if write {
        changes.apply(&plan, playlist.id).await?;
        ensure_idle(&playlist).await?;
    }
    Ok(json!({
        "revision": revision, "primary": primary, "failovers": plan.backups,
        "changed": changed, "links_changed": links_changed, "applied": write,
    }))
}

async fn ensure_idle(playlist: &Playlist) -> laravel::Result<()> {
    if Activity::of(playlist).await?.busy() {
        return Err(laravel::Error::msg("Playlist import or scrubber is active."));
    }
    Ok(())
}

struct Plan {
    plugin: i64,
    owner: i64,
    primary: i64,
    backups: Vec<i64>,
    held: Vec<i64>,
    write: bool,
    now: Timestamp,
    deactivate: bool,
}

impl Plan {
    async fn channels(&self, selection: &Selection, channels: &[Channel]) -> laravel::Result<Vec<i64>> {
        let mut changed = Vec::new();
        for channel in channels {
            let hold = selection.hold.contains(&channel.id);
            let enabled = !hold
                && (channel.id == self.primary
                    || (!self.deactivate
                        && channel.enabled == Some(true)
                        && channel.last_scrubber_live != Some(false)));
            let mut values = Values::new();
            let mut dirty = false;
            if channel.enabled != Some(enabled) || channel.can_merge != Some(!hold) {
                values = values.set("enabled", enabled).set("can_merge", !hold);
                dirty = true;
            }
            if !hold {
                let suffix = if channel.id == self.primary { "0000" } else { "0001" };
                let sort = format!("{}.{suffix}", selection.channel)
                    .parse::<Decimal>()
                    .map_err(|_| laravel::Error::msg("Invalid sort."))?;
                if channel.channel != Some(selection.channel)
                    || channel.stream_id_custom.as_ref() != Some(&selection.stream_id)
                    || channel.sort.as_ref() != Some(&sort)
                {
                    values = values
                        .set("channel", selection.channel)
                        .set("stream_id_custom", selection.stream_id.clone())
                        .set("sort", sort);
                    dirty = true;
                }
                if let Some(group) = selection.group_id
                    && channel.group_id != Some(group)
                {
                    values = values.set("group_id", group);
                    dirty = true;
                }
            }
            if dirty {
                changed.push(channel.id);
                if self.write {
                    db::table("channels")
                        .filter(col("id").eq(channel.id))
                        .update(values.set("updated_at", self.now))
                        .await?;
                }
            }
            if self.write && hold != self.held.contains(&channel.id) {
                if hold {
                    db::table("extension_plugin_channel_holds")
                        .insert(
                            Values::new()
                                .set("channel_id", channel.id)
                                .set("extension_plugin_id", self.plugin)
                                .set("user_id", self.owner),
                        )
                        .await?;
                } else {
                    db::table("extension_plugin_channel_holds")
                        .filter(
                            col("channel_id").eq(channel.id)
                                & col("extension_plugin_id").eq(self.plugin)
                                & col("user_id").eq(self.owner),
                        )
                        .delete()
                        .await?;
                }
            }
        }
        Ok(changed)
    }
}
