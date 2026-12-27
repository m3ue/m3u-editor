//! What the PHP models' hooks did on a save or delete, done by the pages and the Copilot's record
//! tools that write those records: a group's rename and AED profile, a custom playlist tag's
//! rename, an AIOStreams match profile's delete.

use app::copilot::{Context, tools};
use app::models::User;
use app::support::settings::GeneralSettings;
use laravel::db::{self, Values, col};
use laravel::testing::prelude::*;
use serde_json::{Value, json};

async fn user(email: &str) -> laravel::Result<User> {
    let id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", email)
                .set("email", email)
                .set("password", "unused")
                .set("is_admin", true)
                .set("permissions", json!([]))
                .set("created_at", laravel::now())
                .set("updated_at", laravel::now()),
            "id",
        )
        .await?;
    User::query().filter(col("id").eq(id)).first().await?.or_abort(404)
}

async fn insert(table: &str, values: Values) -> laravel::Result<i64> {
    db::table(table).insert_get_id(values, "id").await
}

async fn column<T: laravel::db::Decode + Send + 'static>(table: &str, id: i64, name: &str) -> laravel::Result<T> {
    db::table(table)
        .filter(col("id").eq(id))
        .value::<T>(name)
        .await?
        .or_abort(404)
}

/// A playlist with a live group "News" of one channel: (playlist, uuid, group, channel).
async fn news(owner: &User) -> laravel::Result<(i64, String, i64, i64)> {
    let uuid = laravel::str::uuid().to_string();
    let playlist = insert(
        "playlists",
        Values::new()
            .set("name", "Provider")
            .set("uuid", uuid.clone())
            .set("user_id", owner.id),
    )
    .await?;
    let group = insert(
        "groups",
        Values::new()
            .set("name", "News")
            .set("name_internal", "News")
            .set("type", "live")
            .set("user_id", owner.id)
            .set("playlist_id", playlist),
    )
    .await?;
    let channel = insert(
        "channels",
        Values::new()
            .set("title", "Channel")
            .set("name", "Channel")
            .set("enabled", true)
            .set("user_id", owner.id)
            .set("playlist_id", playlist)
            .set("group_id", group)
            .set("group", "News"),
    )
    .await?;
    Ok((playlist, uuid, group, channel))
}

async fn call(user: User, name: &str, arguments: Value) -> laravel::Result<String> {
    let context = Context {
        user,
        settings: GeneralSettings::load().await?,
    };
    let tool = tools::for_context(&context)
        .into_iter()
        .find(|tool| tool.name() == name)
        .or_abort(404)?;
    tool.run(&context, arguments).await
}

#[laravel::test]
async fn a_renamed_group_renames_its_channels_group(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let (_, _, group, channel) = news(&alice).await?;

    app.put(format!("/groups/{group}"))
        .acting_as(&alice)
        .json(json!({"name": "Headlines"}))
        .await
        .assert_redirect();
    assert_eq!(column::<String>("channels", channel, "group").await?, "Headlines");

    app.put(format!("/groups/{group}/cells"))
        .acting_as(&alice)
        .json(json!({"name": "Top Stories"}))
        .await
        .assert_redirect();
    assert_eq!(column::<String>("channels", channel, "group").await?, "Top Stories");

    // The Copilot's record tools save through the same hooks
    let reply = call(
        alice.clone(),
        "update_record",
        json!({"resource": "groups", "id": group, "data": {"name": "Breaking"}}),
    )
    .await?;
    assert!(reply.starts_with("Updated"), "{reply}");
    assert_eq!(column::<String>("channels", channel, "group").await?, "Breaking");
    Ok(())
}

#[laravel::test]
async fn a_groups_new_aed_profile_clears_the_guides_it_built(app: Application) -> laravel::Result<()> {
    let disk = laravel::storage::fake("local")?;
    let alice = user("alice@example.com").await?;
    let (_, uuid, group, _) = news(&alice).await?;
    let profile = insert(
        "aed_profiles",
        Values::new()
            .set("name", "Sports")
            .set("user_id", alice.id)
            .set("title_format", "{title}")
            .set("event_duration_minutes", 120),
    )
    .await?;
    let cached = async || -> laravel::Result<usize> {
        use laravel::stream::TryStreamExt;
        Ok(disk.files("playlist-epg-files").try_collect::<Vec<_>>().await?.len())
    };

    app.get(format!("/{uuid}/epg.xml")).await.assert_ok();
    assert_eq!(cached().await?, 1, "the guide was cached");
    app.put(format!("/groups/{group}"))
        .acting_as(&alice)
        .json(json!({"aed_profile_id": profile.to_string()}))
        .await
        .assert_redirect();
    assert_eq!(cached().await?, 0, "the new profile clears it");
    Ok(())
}

#[laravel::test]
async fn the_copilot_cannot_put_a_channel_in_a_merged_group(_app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let (playlist, _, group, channel) = news(&alice).await?;
    let merged = insert(
        "groups",
        Values::new()
            .set("name", "Merged")
            .set("name_internal", "Merged")
            .set("type", "live")
            .set("is_merged", true)
            .set("user_id", alice.id)
            .set("playlist_id", playlist),
    )
    .await?;

    let reply = call(
        alice,
        "update_record",
        json!({"resource": "channels", "id": channel, "data": {"group_id": merged}}),
    )
    .await?;
    assert!(reply.contains("merged group"), "{reply}");
    assert_eq!(column::<i64>("channels", channel, "group_id").await?, group);
    Ok(())
}

#[laravel::test]
async fn a_renamed_custom_tag_is_renamed_in_bouquets_and_alias_filters(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let uuid = laravel::str::uuid().to_string();
    let custom = insert(
        "custom_playlists",
        Values::new()
            .set("name", "Mine")
            .set("uuid", uuid.clone())
            .set("user_id", alice.id),
    )
    .await?;
    app.post(format!("/custom-playlists/{custom}/tags/groups"))
        .acting_as(&alice)
        .json(json!({"name": "Sports"}))
        .await
        .assert_redirect();
    let tag: i64 = db::table("tags")
        .filter(col("type").eq(uuid.as_str()))
        .value("id")
        .await?
        .or_abort(404)?;
    let bouquet = insert(
        "bouquets",
        Values::new()
            .set("name", "Bouquet")
            .set("user_id", alice.id)
            .set("custom_playlist_id", custom)
            .set(
                "group_selections",
                json!({"selected_groups": ["Sports", "News"], "selected_categories": ["Sports"]}),
            ),
    )
    .await?;
    let alias = insert(
        "playlist_aliases",
        Values::new()
            .set("name", "Alias")
            .set("uuid", laravel::str::uuid().to_string())
            .set("user_id", alice.id)
            .set("custom_playlist_id", custom)
            .set(
                "group_filter",
                json!({"selected_groups": ["Sports"], "live_group_order": ["News", "Sports"]}),
            ),
    )
    .await?;

    app.put(format!("/custom-playlists/{custom}/tags/groups/{tag}"))
        .acting_as(&alice)
        .json(json!({"name": "Live Sports"}))
        .await
        .assert_redirect();

    // A group tag's rename leaves the series categories alone
    assert_eq!(
        column::<Value>("bouquets", bouquet, "group_selections").await?,
        json!({"selected_groups": ["Live Sports", "News"], "selected_categories": ["Sports"]})
    );
    assert_eq!(
        column::<Value>("playlist_aliases", alias, "group_filter").await?,
        json!({"selected_groups": ["Live Sports"], "live_group_order": ["News", "Live Sports"]})
    );
    Ok(())
}

#[laravel::test]
async fn a_deleted_match_profile_lets_go_of_its_titles(app: Application) -> laravel::Result<()> {
    let alice = user("alice@example.com").await?;
    let (playlist, _, _, channel) = news(&alice).await?;
    let profile = insert(
        "aio_streams_match_profiles",
        Values::new().set("name", "4K").set("user_id", alice.id),
    )
    .await?;
    let series = insert(
        "series",
        Values::new()
            .set("name", "Show")
            .set("import_batch_no", "batch")
            .set("user_id", alice.id)
            .set("playlist_id", playlist)
            .set("aio_match_profile_id", profile),
    )
    .await?;
    db::table("channels")
        .filter(col("id").eq(channel))
        .update(Values::new().set("aio_match_profile_id", profile))
        .await?;

    app.delete(format!("/media-server-integrations/aiostreams-profiles/{profile}"))
        .acting_as(&alice)
        .await
        .assert_redirect();
    for (table, id) in [("channels", channel), ("series", series)] {
        let cleared = db::table(table)
            .filter(col("id").eq(id) & col("aio_match_profile_id").is_null())
            .count()
            .await?;
        assert_eq!(cleared, 1, "the {table} row lets go of the profile");
    }
    assert_eq!(
        db::table("aio_streams_match_profiles")
            .filter(col("id").eq(profile))
            .count()
            .await?,
        0
    );
    Ok(())
}

/// The guide kept the ids and programmes of the output settings it was built with (#1983).
#[laravel::test]
async fn a_playlists_new_output_settings_clear_its_guides(_app: Application) -> laravel::Result<()> {
    use app::playlist::output::epg::{cache_path, clear_cache_for_output_change};

    let disk = laravel::storage::fake("local")?;
    let alice = user("alice@example.com").await?;
    let (playlist, uuid, _, _) = news(&alice).await?;
    let alias_uuid = laravel::str::uuid().to_string();
    insert(
        "playlist_aliases",
        Values::new()
            .set("name", "Alias")
            .set("uuid", alias_uuid.clone())
            .set("user_id", alice.id)
            .set("playlist_id", playlist),
    )
    .await?;
    let mut guides = Vec::new();
    for uuid in [&uuid, &alias_uuid] {
        let output = app::playlist::output::resolve(uuid).await?.or_abort(404)?;
        guides.extend([false, true].map(|compressed| cache_path(&output, compressed)));
    }
    let cached = async || -> laravel::Result<usize> {
        let mut count = 0;
        for guide in &guides {
            count += usize::from(disk.exists(guide).await?);
        }
        Ok(count)
    };
    let fill = async || -> laravel::Result<()> {
        for guide in &guides {
            disk.put(guide, "<tv/>").await?;
        }
        Ok(())
    };

    // Saved through the model's hooks, as the source form does
    for (data, kept) in [
        (json!({"name": "Renamed"}), 4),
        (json!({"id_channel_by": "channel_id"}), 0),
        (json!({"dummy_epg": true}), 0),
    ] {
        fill().await?;
        let before = app::models::Playlist::query().find(playlist).await?.or_abort(404)?;
        let mut after = before.clone();
        if let Some(name) = data["name"].as_str() {
            after.name = name.to_owned();
        }
        if let Some(by) = data["id_channel_by"].as_str() {
            after.id_channel_by = by.to_owned();
        }
        if data["dummy_epg"] == true {
            after.dummy_epg = true;
        }
        app::playlist::actions::save(&before, &after, None, laravel::time::Timestamp::now()).await?;
        assert_eq!(cached().await?, kept, "{data}");
    }

    // Forced numbering only alters number-based ids
    for (id_channel_by, kept) in [("channel_id", 4), ("number", 0)] {
        fill().await?;
        let changed = ["force_channel_numbering"];
        clear_cache_for_output_change("playlists", "playlist_id", playlist, &changed, id_channel_by, true).await?;
        assert_eq!(cached().await?, kept, "{id_channel_by}");
    }
    Ok(())
}
