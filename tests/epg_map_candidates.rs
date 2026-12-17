//! What a candidate build reads from its EPG map (`RustWorker::buildEpgMapCandidates()`, now the
//! panel's build): the hand-picked channels or groups (an empty list is none), the settings as
//! an object, and the review reasons in the app's locale with their `:field` left in.

use app::epg::mapping::CandidateOptions;
use app::models::EpgMap;
use laravel::db::{self, Values};
use laravel::testing::prelude::*;

async fn map(channels: &str, group_ids: &str, settings: Option<&str>) -> laravel::Result<EpgMap> {
    let user_id: i64 = db::table("users")
        .insert_get_id(
            Values::new()
                .set("name", "owner")
                .set("email", laravel::str::uuid().to_string() + "@example.test")
                .set("password", "secret"),
            "id",
        )
        .await?;
    let epg_id: i64 = db::table("epgs")
        .insert_get_id(Values::new().set("name", "Guide").set("user_id", user_id), "id")
        .await?;
    let playlist_id: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", "Provider")
                .set("uuid", laravel::str::uuid())
                .set("user_id", user_id),
            "id",
        )
        .await?;
    let mut values = Values::new()
        .set("name", "Map")
        .set("uuid", laravel::str::uuid())
        .set("user_id", user_id)
        .set("epg_id", epg_id)
        .set("playlist_id", playlist_id)
        .set("channels", serde_json::from_str::<serde_json::Value>(channels)?)
        .set("group_ids", serde_json::from_str::<serde_json::Value>(group_ids)?);
    if let Some(settings) = settings {
        values = values.set("settings", serde_json::from_str::<serde_json::Value>(settings)?);
    }
    let id: i64 = db::table("epg_maps").insert_get_id(values, "id").await?;
    Ok(EpgMap::query()
        .filter(EpgMap::id.eq(id))
        .first()
        .await?
        .expect("the map"))
}

#[laravel::test]
async fn reads_hand_picked_channels_and_the_settings(_app: Application) -> laravel::Result<()> {
    let map = map("[12, 7]", "[]", Some(r#"{"remove_quality_indicators": true}"#)).await?;

    let options = CandidateOptions::for_map(&map);

    assert_eq!(options.map_id, map.id);
    assert_eq!(options.epg_id, map.epg_id);
    assert_eq!(options.user_id, map.user_id);
    assert_eq!(Some(options.playlist_id), map.playlist_id);
    assert_eq!(options.channels, Some(vec![12, 7]));
    assert_eq!(options.group_ids, None);
    assert_eq!(options.settings, json!({ "remove_quality_indicators": true }));
    let reasons = options.reasons.expect("the reasons");
    assert_eq!(reasons.exact, "Exact normalized :field");
    assert_eq!(reasons.preferred_region, "; preferred region");
    Ok(())
}

#[laravel::test]
async fn reads_groups_and_no_settings_as_an_empty_object(_app: Application) -> laravel::Result<()> {
    let map = map("[]", "[3]", None).await?;

    let options = CandidateOptions::for_map(&map);

    assert_eq!(options.channels, None);
    assert_eq!(options.group_ids, Some(vec![3]));
    assert_eq!(options.settings, json!({}));
    Ok(())
}
