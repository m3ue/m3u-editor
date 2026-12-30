//! A source playlist's rules that sync its groups to a custom playlist (`auto_sync`, and
//! `group_sync`'s writes): the channels, series and tags each adds, and what a full sync removes
//! of its own while hand-attached items and the other rules' stay.

use app::custom_playlist::{auto_sync, group_sync};
use app::jobs::{CompleteSyncPhase, RunCustomPlaylistProcessing, SyncCustomPlaylist};
use app::models::{Playlist, SyncRun};
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use laravel::{broadcast, queue};
use serde_json::{Value, json};

struct Setup {
    user_id: i64,
    source: i64,
    custom: i64,
    uuid: String,
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn setup() -> laravel::Result<Setup> {
    let user_id = insert(
        "users",
        Values::new()
            .set("name", "owner")
            .set("email", "owner@example.test")
            .set("password", "secret"),
    )
    .await?;
    let uuid = laravel::str::uuid().to_string();
    let custom = insert(
        "custom_playlists",
        Values::new()
            .set("name", "Favorites")
            .set("uuid", uuid.as_str())
            .set("user_id", user_id),
    )
    .await?;
    Ok(Setup {
        user_id,
        source: source(user_id).await?,
        custom,
        uuid,
    })
}

async fn source(user_id: i64) -> laravel::Result<i64> {
    insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", user_id),
    )
    .await
}

impl Setup {
    /// The same custom playlist, with another source.
    async fn other_source(&self) -> laravel::Result<Self> {
        Ok(Self {
            source: source(self.user_id).await?,
            uuid: self.uuid.clone(),
            ..*self
        })
    }

    async fn group(&self, name: &str, kind: &str) -> laravel::Result<i64> {
        insert(
            "groups",
            Values::new()
                .set("name", name)
                .set("name_internal", name)
                .set("type", kind)
                .set("user_id", self.user_id)
                .set("playlist_id", self.source),
        )
        .await
    }

    async fn channel(&self, group_id: i64, title: &str) -> laravel::Result<i64> {
        insert(
            "channels",
            Values::new()
                .set("title", title)
                .set("group_id", group_id)
                .set("user_id", self.user_id)
                .set("playlist_id", self.source),
        )
        .await
    }

    async fn category(&self, name: &str) -> laravel::Result<i64> {
        insert(
            "categories",
            Values::new()
                .set("name", name)
                .set("name_internal", name)
                .set("user_id", self.user_id)
                .set("playlist_id", self.source),
        )
        .await
    }

    async fn series(&self, category_id: i64, name: &str) -> laravel::Result<i64> {
        insert(
            "series",
            Values::new()
                .set("name", name)
                .set("import_batch_no", "import")
                .set("category_id", category_id)
                .set("user_id", self.user_id)
                .set("playlist_id", self.source),
        )
        .await
    }

    /// A full sync of `groups`, tagged with their own names, with `changes` over it.
    fn rule(&self, groups: &[i64], changes: Value) -> Value {
        let mut rule = json!({
            "enabled": true, "type": "live_groups", "groups": groups, "custom_playlist_id": self.custom,
            "mode": "original", "sync_mode": "full_sync",
        });
        for (key, value) in changes.as_object().expect("an object") {
            rule[key] = value.clone();
        }
        rule
    }

    /// Saves the source's rules and runs those that queue, in order.
    async fn sync(&self, rules: &[Value]) -> laravel::Result<usize> {
        let _broadcasts = broadcast::fake();
        db::table("playlists")
            .filter(col("id").eq(self.source))
            .update(Values::new().set("auto_sync_to_custom_config", json!(rules)))
            .await?;
        let queue = queue::fake();
        auto_sync::sync_after_import(self.source, self.user_id).await?;
        let queued = queue.pushed::<SyncCustomPlaylist>();
        for sync in &queued {
            drop(run(sync.job()).await?);
        }
        Ok(queued.len())
    }

    /// The channels (or series) in the custom playlist, each with its tags there.
    async fn items(&self, kind: &str) -> laravel::Result<Value> {
        let (pivot, key, table, title, morph, tag_type) = match kind {
            "series" => (
                "series_custom_playlist",
                "series_id",
                "series",
                "series.name",
                "App\\Models\\Series",
                format!("{}-category", self.uuid),
            ),
            _ => (
                "channel_custom_playlist",
                "channel_id",
                "channels",
                "channels.title",
                "App\\Models\\Channel",
                self.uuid.clone(),
            ),
        };
        let items: Vec<(i64, String)> = db::table(pivot)
            .join(table, col(format!("{table}.id")).eq(col(format!("{pivot}.{key}"))))
            .filter(col(format!("{pivot}.custom_playlist_id")).eq(self.custom))
            .order_by(col(format!("{table}.id")).asc())
            .select([format!("{table}.id"), title.to_owned()])
            .get()
            .await?;
        let mut listed = Vec::new();
        for (id, title) in items {
            let mut item = vec![title];
            item.extend(tags(morph, id, &tag_type).await?);
            listed.push(json!(item));
        }
        Ok(json!(listed))
    }

    /// The custom playlist's groups (or, with the suffix, its categories).
    async fn groups(&self, suffix: &str) -> laravel::Result<Vec<String>> {
        tags("custom_playlist", self.custom, &format!("{}{suffix}", self.uuid)).await
    }

    async fn attach(&self, channel_id: i64) -> laravel::Result<()> {
        db::table("channel_custom_playlist")
            .insert(
                Values::new()
                    .set("channel_id", channel_id)
                    .set("custom_playlist_id", self.custom),
            )
            .await
            .map(|_| ())
    }

    /// The groups the source's rules have left.
    async fn rule_groups(&self) -> laravel::Result<Value> {
        let rules = db::table("playlists")
            .filter(col("id").eq(self.source))
            .value::<Value>("auto_sync_to_custom_config")
            .await?
            .expect("the rules");
        Ok(rules
            .as_array()
            .expect("a list")
            .iter()
            .map(|rule| rule["groups"].clone())
            .collect())
    }
}

/// Runs a queued sync, answering the jobs it queued itself.
async fn run(sync: &SyncCustomPlaylist) -> laravel::Result<queue::QueueFake> {
    let queue = queue::fake().except::<SyncCustomPlaylist>();
    SyncCustomPlaylist {
        playlist_id: sync.playlist_id,
        options: sync.options.clone(),
        context: sync.context.clone(),
    }
    .dispatch_sync()
    .await?;
    Ok(queue)
}

/// Runs a sync run's queued rule as its job does, the next rule queued on the test's fake.
async fn run_in_pipeline(sync: &SyncCustomPlaylist, run_id: i64) -> laravel::Result<()> {
    group_sync::sync(&sync.options).await.map_err(laravel::Error::msg)?;
    auto_sync::completed(
        &serde_json::from_value(sync.context["rule"].clone())?,
        &sync.options.active_group_ids,
        run_id,
        serde_json::from_value(sync.context["pending"].clone())?,
    )
    .await
}

/// The names of an item's tags of a type, in their order.
async fn tags(morph: &str, id: i64, tag_type: &str) -> laravel::Result<Vec<String>> {
    let tags: Vec<(String,)> = db::table("tags")
        .join("taggables", col("tags.id").eq(col("taggables.tag_id")))
        .filter(col("taggables.taggable_type").eq(morph))
        .filter(col("taggables.taggable_id").eq(id))
        .filter(col("tags.type").eq(tag_type))
        .order_by(col("tags.order_column").asc())
        .select([db::raw!("tags.name::json->>'en'").alias("name")])
        .get()
        .await?;
    Ok(tags.into_iter().map(|(name,)| name).collect())
}

async fn change(table: &str, id: i64, values: Values) -> laravel::Result<()> {
    db::table(table).filter(col("id").eq(id)).update(values).await?;
    Ok(())
}

async fn trash(group_id: i64) -> laravel::Result<()> {
    change(
        "groups",
        group_id,
        Values::new().set("deleted_at", db::raw!("now()::timestamp")),
    )
    .await
}

#[laravel::test]
async fn a_groups_channels_are_added_under_its_name(_app: Application) -> laravel::Result<()> {
    let setup = setup().await?;
    let news = setup.group("News", "live").await?;
    let zero = setup.group("0", "live").await?;
    let left_out = setup.group("Sports", "live").await?;
    setup.channel(news, "One").await?;
    setup.channel(zero, "Two").await?;
    setup.channel(left_out, "Three").await?;
    let clone = setup.channel(news, "Failover clone").await?;
    change("channels", clone, Values::new().set("is_aio_failover_clone", true)).await?;
    let rules = [setup.rule(&[news, zero], json!({}))];

    assert_eq!(setup.sync(&rules).await?, 1);
    let synced = json!([["One", "News"], ["Two", "0"]]);
    assert_eq!(setup.items("channel").await?, synced);
    assert_eq!(setup.groups("").await?, ["News", "0"]);

    // Another run changes nothing, and new channels join
    setup.sync(&rules).await?;
    assert_eq!(setup.items("channel").await?, synced);
    setup.channel(news, "Four").await?;
    setup.sync(&rules).await?;
    assert_eq!(
        setup.items("channel").await?,
        json!([["One", "News"], ["Two", "0"], ["Four", "News"]])
    );
    Ok(())
}

#[laravel::test]
async fn a_rule_can_give_every_group_one_tag(_app: Application) -> laravel::Result<()> {
    let setup = setup().await?;
    let news = setup.group("News", "live").await?;
    let films = setup.group("Films", "vod").await?;
    setup.channel(news, "One").await?;
    setup.channel(films, "Movie").await?;

    setup
        .sync(&[
            setup.rule(&[news], json!({"mode": "create", "new_category": "Mine"})),
            setup.rule(
                &[films],
                json!({"type": "vod_groups", "mode": "select", "category": "Mine"}),
            ),
        ])
        .await?;
    assert_eq!(
        setup.items("channel").await?,
        json!([["One", "Mine"], ["Movie", "Mine"]])
    );
    assert_eq!(setup.groups("").await?, ["Mine"]);

    // Retagged by the rule's new mode rather than tagged twice, and the empty tag goes
    setup.sync(&[setup.rule(&[news, films], json!({}))]).await?;
    assert_eq!(
        setup.items("channel").await?,
        json!([["One", "News"], ["Movie", "Films"]])
    );
    assert_eq!(setup.groups("").await?, ["News", "Films"]);

    // A shared tag left empty adds the channels untagged
    let more = setup.group("More", "live").await?;
    setup.channel(more, "Two").await?;
    setup
        .sync(&[setup.rule(
            &[more],
            json!({"mode": "select", "category": "", "sync_mode": "add_only"}),
        )])
        .await?;
    assert_eq!(setup.items("channel").await?[2], json!(["Two"]));
    Ok(())
}

#[laravel::test]
async fn rules_that_are_off_or_incomplete_do_nothing(_app: Application) -> laravel::Result<()> {
    let setup = setup().await?;
    let news = setup.group("News", "live").await?;
    setup.channel(news, "One").await?;

    let queued = setup
        .sync(&[
            setup.rule(&[news], json!({"enabled": false})),
            setup.rule(&[], json!({})),
            setup.rule(&[news], json!({"custom_playlist_id": null})),
            // Deleted since
            setup.rule(&[news], json!({"custom_playlist_id": setup.custom + 1})),
        ])
        .await?;

    assert_eq!(queued, 0);
    assert_eq!(setup.items("channel").await?, json!([]));
    Ok(())
}

#[laravel::test]
async fn a_full_sync_removes_only_what_the_rule_added(_app: Application) -> laravel::Result<()> {
    let setup = setup().await?;
    let news = setup.group("News", "live").await?;
    let sports = setup.group("Sports", "live").await?;
    let kept = setup.channel(news, "Kept").await?;
    let moved = setup.channel(news, "Moved").await?;
    let ungrouped = setup.channel(news, "Ungrouped").await?;
    let deleted = setup.channel(news, "Deleted").await?;
    // Attached by hand: from an unselected group, from none, and from the rule's own group
    let by_hand = setup.channel(sports, "By hand").await?;
    let custom = setup.channel(sports, "Custom").await?;
    let first = setup.channel(news, "By hand first").await?;
    change("channels", custom, Values::new().set("group_id", None::<i64>)).await?;
    for id in [by_hand, custom, first] {
        setup.attach(id).await?;
    }
    let add_only = setup.rule(&[news], json!({"sync_mode": "add_only"}));
    setup.sync(std::slice::from_ref(&add_only)).await?;
    let all = setup.items("channel").await?;
    assert_eq!(all.as_array().expect("a list").len(), 7);

    change("channels", moved, Values::new().set("group_id", sports)).await?;
    change("channels", ungrouped, Values::new().set("group_id", None::<i64>)).await?;
    change("channels", first, Values::new().set("group_id", sports)).await?;
    setup.sync(&[add_only]).await?;
    assert_eq!(setup.items("channel").await?, all);

    db::table("channels").filter(col("id").eq(deleted)).delete().await?;
    setup.sync(&[setup.rule(&[news], json!({}))]).await?;
    assert_eq!(
        setup.items("channel").await?,
        json!([["Kept", "News"], ["By hand"], ["Custom"], ["By hand first", "News"]])
    );

    // The last of a group's channels takes its tag along
    db::table("channels")
        .filter(col("id").is_in([kept, first]))
        .delete()
        .await?;
    setup.sync(&[setup.rule(&[news, sports], json!({}))]).await?;
    assert_eq!(
        setup.items("channel").await?,
        json!([["Moved", "Sports"], ["By hand", "Sports"], ["Custom"]])
    );
    assert_eq!(setup.groups("").await?, ["Sports"]);
    Ok(())
}

#[laravel::test]
async fn rules_sharing_a_custom_playlist_keep_each_others_channels(_app: Application) -> laravel::Result<()> {
    let setup = setup().await?;
    let news = setup.group("News", "live").await?;
    let sports = setup.group("Sports", "live").await?;
    let bulletin = setup.channel(news, "Bulletin").await?;
    setup.channel(sports, "Match").await?;
    let both = json!([["Bulletin", "News"], ["Match", "Sports"]]);
    let rules = [setup.rule(&[news], json!({})), setup.rule(&[sports], json!({}))];

    for _ in 0..2 {
        setup.sync(&rules).await?;
        assert_eq!(setup.items("channel").await?, both);
    }

    // A filtered rule drops its own unmatched channel, never the sibling's
    let filter = json!({"channel_name_patterns": ["^Never$"]});
    setup
        .sync(&[setup.rule(&[news], json!({})), setup.rule(&[sports], filter.clone())])
        .await?;
    assert_eq!(setup.items("channel").await?, json!([["Bulletin", "News"]]));

    // Nor what a sibling adds from the same group without the filter
    setup
        .sync(&[setup.rule(&[news, sports], json!({})), setup.rule(&[news], filter)])
        .await?;
    assert_eq!(setup.items("channel").await?, both);

    // Moved to a group neither selects, a channel could be either rule's, so it stays until
    // the custom playlist has one rule left
    let other = setup.group("Other", "live").await?;
    change("channels", bulletin, Values::new().set("group_id", other)).await?;
    setup.sync(&rules).await?;
    assert_eq!(setup.items("channel").await?, both);
    setup.sync(&[setup.rule(&[news], json!({}))]).await?;
    assert_eq!(setup.items("channel").await?, json!([]));
    Ok(())
}

#[laravel::test]
async fn another_sources_channels_and_their_tag_stay(_app: Application) -> laravel::Result<()> {
    let setup = setup().await?;
    let other = setup.other_source().await?;
    let news = setup.group("News", "live").await?;
    let bulletin = setup.channel(news, "Bulletin").await?;
    let same_name = other.group("News", "live").await?;
    other.channel(same_name, "Headlines").await?;
    setup.sync(&[setup.rule(&[news], json!({}))]).await?;
    other.sync(&[other.rule(&[same_name], json!({}))]).await?;

    db::table("channels").filter(col("id").eq(bulletin)).delete().await?;
    setup.sync(&[setup.rule(&[news], json!({}))]).await?;

    assert_eq!(setup.items("channel").await?, json!([["Headlines", "News"]]));
    assert_eq!(setup.groups("").await?, ["News"]);
    Ok(())
}

#[laravel::test]
async fn a_deleted_group_leaves_the_custom_playlist_and_the_rules(_app: Application) -> laravel::Result<()> {
    let setup = setup().await?;
    let news = setup.group("News", "live").await?;
    let sports = setup.group("Sports", "live").await?;
    setup.channel(news, "Bulletin").await?;
    setup.channel(sports, "Match").await?;
    let rules = [
        setup.rule(&[news, sports], json!({})),
        // Another type's rule isn't the group's to change
        setup.rule(&[sports], json!({"type": "vod_groups", "enabled": false})),
    ];
    setup.sync(&rules).await?;

    trash(sports).await?;
    setup.sync(&rules).await?;
    assert_eq!(setup.items("channel").await?, json!([["Bulletin", "News"]]));
    assert_eq!(setup.groups("").await?, ["News"]);
    assert_eq!(setup.rule_groups().await?, json!([[news], [sports]]));

    // Even the rule's only group
    trash(news).await?;
    setup.sync(&[setup.rule(&[news], json!({}))]).await?;
    assert_eq!(setup.items("channel").await?, json!([]));
    assert_eq!(setup.groups("").await?, Vec::<String>::new());
    assert_eq!(setup.rule_groups().await?, json!([[]]));
    Ok(())
}

#[laravel::test]
async fn a_rule_can_pick_channels_and_name_patterns(_app: Application) -> laravel::Result<()> {
    let setup = setup().await?;
    let news = setup.group("News", "live").await?;
    let picked = setup.channel(news, "Picked").await?;
    setup.channel(news, "US: World").await?;
    let renamed = setup.channel(news, "Local").await?;
    change("channels", renamed, Values::new().set("title_custom", "US: Local")).await?;
    let own_title = setup.channel(news, "US: Hidden").await?;
    change("channels", own_title, Values::new().set("title_custom", "Hidden")).await?;
    let by_hand = setup.channel(news, "By hand").await?;
    setup.attach(by_hand).await?;
    let filtered = |channels: &[i64], patterns: &[&str]| {
        setup.rule(
            &[news],
            json!({"channels": channels, "channel_name_patterns": patterns}),
        )
    };

    // One pattern that doesn't compile matches nothing, and the others still do
    setup.sync(&[filtered(&[picked], &["^US: ", "(", ""])]).await?;
    assert_eq!(
        setup.items("channel").await?,
        json!([
            ["Picked", "News"],
            ["US: World", "News"],
            ["Local", "News"],
            ["By hand"]
        ])
    );

    // Narrowed, the rule takes out what it no longer matches
    setup.sync(&[filtered(&[], &["World$"])]).await?;
    assert_eq!(
        setup.items("channel").await?,
        json!([["US: World", "News"], ["By hand"]])
    );
    Ok(())
}

#[laravel::test]
async fn a_categorys_series_follow_it(_app: Application) -> laravel::Result<()> {
    let setup = setup().await?;
    let drama = setup.category("Drama").await?;
    let comedy = setup.category("Comedy").await?;
    setup.series(drama, "Kept").await?;
    let moved = setup.series(drama, "Moved").await?;
    let deleted = setup.series(comedy, "Deleted").await?;
    // A channel with a series' id is left alone
    let news = setup.group("News", "live").await?;
    let channel = setup.channel(news, "Channel").await?;
    setup.attach(channel).await?;
    let rules = [setup.rule(&[drama, comedy], json!({"type": "series_categories"}))];

    setup.sync(&rules).await?;
    assert_eq!(
        setup.items("series").await?,
        json!([["Kept", "Drama"], ["Moved", "Drama"], ["Deleted", "Comedy"]])
    );
    assert_eq!(setup.groups("-category").await?, ["Drama", "Comedy"]);

    let other = setup.category("Other").await?;
    change("series", moved, Values::new().set("category_id", other)).await?;
    db::table("series").filter(col("id").eq(deleted)).delete().await?;
    setup.sync(&rules).await?;
    assert_eq!(setup.items("series").await?, json!([["Kept", "Drama"]]));
    assert_eq!(setup.groups("-category").await?, ["Drama"]);
    assert_eq!(setup.items("channel").await?, json!([["Channel"]]));
    Ok(())
}

#[laravel::test]
async fn a_sync_run_takes_its_new_groups_then_the_next_rule(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let setup = setup().await?;
    let started = "2026-01-02 00:00:00";
    let created = |time: &'static str| {
        Values::new()
            .set("new", true)
            .set("created_at", db::raw!("{time}::timestamp"))
    };
    let news = setup.group("News", "live").await?;
    let added = setup.group("Added", "live").await?;
    change("groups", added, created("2026-01-02 00:01:00")).await?;
    // Back from the trash, flagged new for the sync log
    let restored = setup.group("Restored", "live").await?;
    change("groups", restored, created("2026-01-01 00:00:00")).await?;
    let films = setup.group("Films", "vod").await?;
    change("groups", films, created("2026-01-02 00:01:00")).await?;
    for (group, title) in [
        (news, "Bulletin"),
        (added, "First"),
        (restored, "Old"),
        (films, "Movie"),
    ] {
        setup.channel(group, title).await?;
    }
    let new_only = setup.rule(&[], json!({"group_filter": "new_only"}));
    change(
        "playlists",
        setup.source,
        Values::new().set(
            "auto_sync_to_custom_config",
            json!([new_only, setup.rule(&[news], json!({}))]),
        ),
    )
    .await?;
    let run_id = insert(
        "sync_runs",
        Values::new()
            .set("playlist_id", setup.source)
            .set("user_id", setup.user_id)
            .set("status", "running")
            .set("phases", json!([]))
            .set("phase_statuses", json!({}))
            .set("context", json!({}))
            .set("started_at", db::raw!("{started}::timestamp")),
    )
    .await?;
    let playlist = Playlist::query().find(setup.source).await?.expect("the source");
    let sync_run = SyncRun::query().find(run_id).await?.expect("the run");

    let queue = queue::fake();
    auto_sync::start(&playlist, &sync_run).await?;
    let first = queue.pushed::<SyncCustomPlaylist>();
    assert_eq!(first.len(), 1);
    run_in_pipeline(first[0].job(), run_id).await?;
    assert_eq!(setup.items("channel").await?, json!([["First", "Added"]]));

    let both = queue.pushed::<SyncCustomPlaylist>();
    assert_eq!(both.len(), 2);
    assert!(queue.pushed::<CompleteSyncPhase>().is_empty());
    run_in_pipeline(both[1].job(), run_id).await?;
    // The rule for News keeps what the other added
    assert_eq!(
        setup.items("channel").await?,
        json!([["Bulletin", "News"], ["First", "Added"]])
    );
    assert_eq!(queue.pushed::<CompleteSyncPhase>()[0].job().sync_run_id, run_id);

    // The next run has no new groups, so only the other rule's work, which removes nothing
    change(
        "sync_runs",
        run_id,
        Values::new().set("started_at", db::raw!("'2026-01-03 00:00:00'::timestamp")),
    )
    .await?;
    let sync_run = SyncRun::query().find(run_id).await?.expect("the run");
    let queue = queue::fake();
    auto_sync::start(&playlist, &sync_run).await?;
    let only = queue.pushed::<SyncCustomPlaylist>();
    assert_eq!(only[0].job().options.group_ids, [news]);
    run_in_pipeline(only[0].job(), run_id).await?;
    assert_eq!(queue.pushed::<SyncCustomPlaylist>().len(), 1);
    assert_eq!(
        setup.items("channel").await?,
        json!([["Bulletin", "News"], ["First", "Added"]])
    );
    Ok(())
}

#[laravel::test]
async fn a_finished_rule_notifies_and_queues_the_processing(_app: Application) -> laravel::Result<()> {
    let _broadcasts = broadcast::fake();
    let setup = setup().await?;
    let news = setup.group("News", "live").await?;
    setup.channel(news, "One").await?;
    let sort = json!({"enabled": true, "action": "sort_alpha"});
    change(
        "custom_playlists",
        setup.custom,
        Values::new().set(
            "processing_config",
            json!([{"enabled": false, "action": "recount"}, sort]),
        ),
    )
    .await?;
    change(
        "playlists",
        setup.source,
        Values::new().set("auto_sync_to_custom_config", json!([setup.rule(&[news], json!({}))])),
    )
    .await?;

    let queue = queue::fake();
    auto_sync::sync_after_import(setup.source, setup.user_id).await?;
    let queued = run(queue.pushed::<SyncCustomPlaylist>()[0].job()).await?;

    let processing = queued.pushed::<RunCustomPlaylistProcessing>();
    assert_eq!(processing.len(), 1);
    let options = &processing[0].job().options;
    assert_eq!(
        (options.custom_playlist_id, &options.rules),
        (setup.custom, &vec![sort])
    );
    let (body,): (String,) = db::table("notifications")
        .select([db::raw!("data::json->>'body'").alias("body")])
        .filter(col("notifiable_id").eq(setup.user_id))
        .first()
        .await?
        .expect("the notification");
    assert_eq!(
        body,
        "Groups have been synced to the custom playlist for \"Favorites\"."
    );
    Ok(())
}
